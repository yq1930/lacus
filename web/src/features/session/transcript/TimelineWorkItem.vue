<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { ArrowDown, Check, ChevronRight, Copy, ExternalLink, FileDiff, LoaderCircle, Maximize2, MessageSquarePlus, Minimize2, Search, SquareTerminal, WrapText, Wrench, X } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { copyText } from "../../../clipboard"
import { LINK_CONTEXT } from "../../../components/link-context"
import { recentlyComposing } from "../../../components/dialog-ime"
import DiffLines from "../../../components/DiffLines.vue"
import { useSecretMask } from "../../../secret-mask"
import { toolImage } from "../../../tool-images"
import { diffLines, resolveToolDisplay, type DiffLine } from "./tool-display"
import { EXPANDED_SECTIONS, hasToolDetails, inputString as toolInput, MAX_PANEL_CHARS, sectionStateKey, toolPanel, type PanelSection } from "./tool-panel"
import { editStats, readPaths, readResultLines, searchResultMatches, type WorkItem } from "./work"
import { COMMAND_PLACE, moveCommand, outputTail, useLiveOutput, type CommandSource } from "./live-output"
import { formatElapsedSeconds, formatToolDuration, TIMELINE_NOW } from "./timeline-time"
import { shortcutText } from "../../../app/shortcuts"
import { useChatStore } from "../../../stores/chat"
import { useFilesStore } from "../../../stores/files"
import { usePanesStore } from "../../../stores/panes"
import { useTerminalsStore } from "../../../stores/terminals"
import { useUiStore } from "../../../stores/ui"
import { localizeBackendText } from "../backend-text"
import { useToastStore } from "../../../stores/toast"
import { outputWrap, sendCommandToTerminal, toggleOutputWrap } from "../../../components/markdown-code"
import TimelineThinkingCard from "./TimelineThinkingCard.vue"
import { parseAnsi, stripAnsi, type AnsiSpan } from "./ansi"
import { fileLanguage } from "../../panes/files/file-language"
import { memberActivityOf, memberStepCountOf } from "../../panes/members/member-live"

/**
 * One step of a turn's work: an icon for its kind, then what it did. A tool call names
 * its action and target and opens on its input and output, and a command under way shows
 * the last lines of its output. A thought is TimelineThinkingCard's own. `live` is the step
 * a folded group shows while it runs: a thought in its live card, a tool call as a row that
 * does not open.
 */
const props = withDefaults(defineProps<{ item: WorkItem; expanded: boolean; live?: boolean; inGroup?: boolean }>(), { live: false, inGroup: false })
/** The lines of its output a command under way shows under its row. */
const COMMAND_TAIL_LINES = 3
const emit = defineEmits<{ toggle: []; openImage: [src: string] }>()
const { t, locale } = useI18n()
const shown = useSecretMask()

const thinking = computed(() => props.item.kind === "thinking" ? props.item : undefined)
const tool = computed(() => props.item.kind === "tool" ? props.item : undefined)
const display = computed(() => tool.value === undefined ? undefined : resolveToolDisplay(tool.value.name, tool.value.input))
const label = computed(() => {
  const current = display.value
  if (current === undefined || tool.value === undefined) return ""
  return current.labelKey === "prompt.useTool" ? tool.value.name : t(current.labelKey)
})

const running = computed(() => tool.value?.status === "running")

function inputString(key: string): string | undefined {
  return tool.value === undefined ? undefined : toolInput(tool.value, key)
}

const link = inject(LINK_CONTEXT, undefined)
const files = useFilesStore()
const panes = usePanesStore()
const terminals = useTerminalsStore()
const toast = useToastStore()
const ui = useUiStore()
const now = inject(TIMELINE_NOW, undefined)
/** The Session whose file panel opens a file this call touched; absent in a transcript without one. */
const fileSession = computed(() => {
  const context = link?.value
  return context?.filePane === true && typeof context.sessionId === "string" && context.sessionId !== "" ? context.sessionId : undefined
})
/** The single file a file tool touched, when this transcript has a file panel to open it in. */
const fileTarget = computed<{ sessionId: string; path: string; line?: number } | undefined>(() => {
  const call = tool.value
  const sessionId = fileSession.value
  if (call === undefined || sessionId === undefined) return undefined
  const isLsp = call.name.trim().toLowerCase() === "lsp"
  if (display.value?.renderer !== "file" && !isLsp) return undefined
  const paths = readPaths(call.input)
  const rawLine = isLsp ? call.input.line : call.input.offset
  const line = typeof rawLine === "number" && Number.isFinite(rawLine) && rawLine >= 1 ? Math.floor(rawLine) : undefined
  if (paths.length > 1) return undefined
  const path = paths.length === 1 ? paths[0] : inputString("path")
  if (path === undefined) return undefined
  return { sessionId, path, ...(line === undefined ? {} : { line }) }
})
async function openFileAt(sessionId: string, path: string, line?: number): Promise<void> {
  try {
    const opened = await files.open(sessionId, path, line === undefined ? undefined : { line })
    if (unmounted) return
    if (!opened) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
      return
    }
    panes.show(sessionId, "files")
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}
async function openFile(): Promise<void> {
  const target = fileTarget.value
  if (target !== undefined) await openFileAt(target.sessionId, target.path, target.line)
}
function jumpToFileLine(line: number): void {
  const target = fileTarget.value
  if (target !== undefined) void openFileAt(target.sessionId, target.path, line)
}
function openSectionFile(path: string | undefined): void {
  const sessionId = fileSession.value
  if (sessionId === undefined || path === undefined) return
  void openFileAt(sessionId, path)
}

/** A finished `exec` call's command, ready to send to a terminal again. */
const rerunCommand = computed(() => {
  const call = tool.value
  const sessionId = fileSession.value
  const context = link?.value
  if (call?.name !== "exec" || call.status === "running" || props.live || sessionId === undefined || context === undefined || !terminals.available) return undefined
  const command = inputString("command")
  if (command === undefined || command.trim() === "") return undefined
  return { sessionId, base: inputString("cwd") || context.base, command }
})
const sendingCommand = ref(false)
async function sendToTerminal(): Promise<void> {
  const target = rerunCommand.value
  if (target === undefined || sendingCommand.value) return
  sendingCommand.value = true
  try {
    await sendCommandToTerminal(target.sessionId, target.base, target.command, { panes, terminals, toast, t })
  } finally {
    if (!unmounted) sendingCommand.value = false
  }
}

/**
 * A command under way, by its call while the call waits on it, then by the background task it
 * became until that ends: its output so far, the last lines folded and all of it open.
 */
const place = inject(COMMAND_PLACE, undefined)
const chat = useChatStore()
const commandSource = computed<CommandSource | undefined>(() => {
  const call = tool.value
  if (call?.name !== "exec") return undefined
  if (call.status === "running") return { callId: call.callId }
  const where = place?.value
  const task = where === undefined ? undefined : chat.views[where.sessionId]?.backgroundTasks.find((entry) => entry.callId === call.callId && entry.branchId === where.branchId && entry.finish === undefined)
  return task === undefined ? undefined : { taskId: task.taskId }
})
const liveOutput = useLiveOutput(place, commandSource)
const liveRaw = computed(() => commandSource.value === undefined ? "" : liveOutput.text.value.replace(/\s+$/, ""))
const liveText = computed(() => liveRaw.value.slice(-MAX_PANEL_CHARS))
const commandTail = computed(() => liveText.value !== "" && (props.live || !props.expanded) ? outputTail(shown.value(liveText.value), COMMAND_TAIL_LINES) : [])
/** A command its call waits on can move to the background, where it runs on as the call returns. */
const movable = computed(() => commandSource.value !== undefined && "callId" in commandSource.value && liveOutput.movable.value)
const moveKeys = shortcutText("moveToBackground")
const moving = ref(false)
async function moveToBackground(): Promise<void> {
  const where = place?.value
  const call = tool.value
  if (where === undefined || call === undefined || moving.value) return
  moving.value = true
  try {
    await moveCommand(where.sessionId, where.branchId, call.callId)
  } finally {
    if (!unmounted) moving.value = false
  }
}

const isError = computed(() => tool.value?.status === "error")
const commandExitCode = computed<number | undefined>(() => {
  const call = tool.value
  if (call === undefined || call.category !== "command" || !isError.value || running.value) return undefined
  const raw = stripAnsi(call.result?.text ?? "")
  if (raw === "") return undefined
  const anchored = [...raw.matchAll(/^Command exited with code (-?\d+)\b/gm)]
  const fallback = anchored.length > 0
    ? anchored
    : [...raw.matchAll(/\b(?:exit(?:ed with)?\s+code|exit\s+status|returned\s+exit\s+code)\s*[:=]?\s*(-?\d+)\b/gi)]
  const last = fallback.at(-1)
  if (last === undefined) return undefined
  const code = Number.parseInt(last[1]!, 10)
  return Number.isFinite(code) && code !== 0 ? code : undefined
})
const canOpenChanges = computed(() => tool.value?.category === "edit" && !props.live && fileSession.value !== undefined)
function openInChanges(): void {
  const sessionId = fileSession.value
  if (sessionId === undefined) return
  panes.show(sessionId, "changes")
}
const commandCopyText = computed(() => {
  const call = tool.value
  if (call === undefined || display.value?.renderer !== "command") return undefined
  const command = inputString("command")
  return command === undefined || command.trim() === "" ? undefined : shown.value(command)
})
const fileCopyText = computed(() => {
  const call = tool.value
  if (call === undefined || display.value?.renderer !== "file") return undefined
  const listed = readPaths(call.input)
  const single = inputString("path")
  const paths = listed.length > 0 ? listed : single === undefined || single.trim() === "" ? [] : [single]
  if (paths.length === 0) return undefined
  const base = link?.value?.base
  const root = base === undefined ? "" : base.replace(/\\/g, "/").replace(/\/+$/, "")
  const relative = paths.map((path) => {
    const normalized = path.replace(/\\/g, "/")
    return root !== "" && normalized.startsWith(`${root}/`) ? normalized.slice(root.length + 1) : normalized.replace(/^(\.\/)+/, "")
  }).filter((path) => path !== "")
  return relative.length === 0 ? undefined : shown.value(relative.join("\n"))
})
const copiedTool = ref<"command" | "file">()
let copiedToolTimer: ReturnType<typeof setTimeout> | undefined
async function copyTool(kind: "command" | "file", value: string | undefined): Promise<void> {
  if (value === undefined || value === "") return
  try {
    await copyText(value)
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
    return
  }
  if (unmounted) return
  copiedTool.value = kind
  clearTimeout(copiedToolTimer)
  copiedToolTimer = setTimeout(() => {
    copiedToolTimer = undefined
    if (!unmounted && copiedTool.value === kind) copiedTool.value = undefined
  }, 1500)
}
const canAskAiFix = computed(() => isError.value && !props.live && fileSession.value !== undefined)
/** Cleaned first non-empty line of a failed tool's output, shown under collapsed error rows. */
const errorSummary = computed(() => {
  if (!isError.value || props.expanded || props.live) return ""
  const raw = tool.value?.result?.text ?? ""
  if (raw === "") return ""
  const first = stripAnsi(shown.value(raw)).split(/\r?\n/).map((line) => line.trim()).find((line) => line !== "") ?? ""
  if (first === "") return ""
  return first.length <= 108 ? first : `${first.slice(0, 107).trimEnd()}…`
})
/** Concise 1-line Claude Code `⎿` result preview for completed collapsed tool rows (standalone or inside an expanded group). */
const resultSummary = computed(() => {
  const call = tool.value
  if (call === undefined || props.live || props.expanded || running.value || isError.value) return ""
  const raw = call.result?.text ?? ""
  if (raw === "") return ""
  const cleaned = stripAnsi(shown.value(raw))
  if (call.category === "read") {
    const count = readResultLines(cleaned)
    return count > 0 ? t("work.resultReadLines", { count }, count) : ""
  }
  if (call.category === "search") {
    const matches = searchResultMatches(cleaned)
    if (matches !== undefined) return matches > 0 ? t("work.resultMatches", { count: matches }, matches) : t("work.resultNoMatches")
    const lines = cleaned.split(/\r?\n/).filter((line) => line.trim() !== "")
    return lines.length > 0 ? t("work.resultMatches", { count: lines.length }, lines.length) : t("work.resultNoMatches")
  }
  if (call.category === "edit") return ""
  if (props.inGroup && call.category !== "command") return ""
  const nonEmpty = cleaned.split(/\r?\n/).map((line) => line.trim()).filter((line) => line !== "")
  if (nonEmpty.length === 0) return ""
  const headline = call.category === "command"
    ? ([...nonEmpty].reverse().find((line) => !/^[-=_*─━═\s]+$/.test(line)) ?? nonEmpty[0]!)
    : nonEmpty[0]!
  if (nonEmpty[0]!.startsWith("{") || nonEmpty[0]!.startsWith("[") || headline.startsWith("{") || headline.startsWith("[") || headline === "}" || headline === "]") return ""
  const clipped = headline.length <= 84 ? headline : `${headline.slice(0, 83).trimEnd()}…`
  return nonEmpty.length > 1
    ? `${clipped} · ${t("work.resultMoreLines", { count: nonEmpty.length - 1 }, nonEmpty.length - 1)}`
    : clipped
})
const isDiffOnly = computed(() => sections.value.length === 1 && sections.value[0]?.body === "diff")
/** Matching subagent task when this row is a delegate/subagent call, enabling live activity & 1-click transcript open. */
const delegateMember = computed(() => {
  const call = tool.value
  const sessionId = fileSession.value
  if (call === undefined || call.category !== "delegate" || sessionId === undefined) return undefined
  const members = chat.views[sessionId]?.members ?? []
  if (members.length === 0) return undefined
  const prompt = (inputString("prompt") ?? inputString("task") ?? inputString("description") ?? "").trim()
  const firstPromptLine = prompt.split("\n")[0]?.trim() ?? ""
  if (firstPromptLine !== "") {
    const matching = members.filter((member) => member.prompt.trim().startsWith(firstPromptLine))
    if (matching.length > 0) {
      const startedAt = call.startedAt
      if (startedAt === undefined || matching.length === 1) return matching[0]
      let best = matching[0]!
      let bestDelta = Math.abs(best.startedAt - startedAt)
      for (const member of matching.slice(1)) {
        const delta = Math.abs(member.startedAt - startedAt)
        if (delta < bestDelta) {
          best = member
          bestDelta = delta
        }
      }
      return best
    }
  }
  const startedAt = call.startedAt
  if (startedAt !== undefined) {
    let best: typeof members[number] | undefined
    let bestDelta = 10_000
    for (const member of members) {
      const delta = Math.abs(member.startedAt - startedAt)
      if (delta < bestDelta) {
        bestDelta = delta
        best = member
      }
    }
    if (best !== undefined) return best
  }
  return undefined
})
const delegateLive = computed(() => {
  const member = delegateMember.value
  if (member === undefined) return undefined
  const memberView = member.sessionId === undefined ? undefined : chat.views[member.sessionId]
  const activity = memberActivityOf(member, memberView, t)
  const steps = memberStepCountOf(memberView)
  return {
    requestId: member.requestId,
    running: member.finish === undefined,
    activity,
    steps,
  }
})
function openDelegateMember(): void {
  const sessionId = fileSession.value
  const requestId = delegateLive.value?.requestId
  if (sessionId !== undefined && requestId !== undefined) panes.openMember(sessionId, requestId)
}
const ASK_AI_MAX_LINES = 30
const ASK_AI_MAX_CHARS = 4000
function tailForAi(text: string): string {
  const clean = stripAnsi(text).replace(/\r\n?/g, "\n")
  const tail = clean.split("\n").slice(-ASK_AI_MAX_LINES).join("\n").trim()
  return tail.length > ASK_AI_MAX_CHARS ? tail.slice(-ASK_AI_MAX_CHARS) : tail
}
function askAiToFix(): void {
  const call = tool.value
  const sessionId = fileSession.value
  if (call === undefined || sessionId === undefined) return
  const toolLabel = call.primary ? `${call.name} (${shown.value(call.primary)})` : call.name
  const currentSections = panel.value !== undefined ? sections.value : toolPanel(call, t).sections
  const outputSection = currentSections.find((section) => section.id === "output" || section.id === "live")
  const rawOutput = outputSection?.rawCopy ?? outputSection?.copy ?? ""
  const tailLines = tailForAi(shown.value(rawOutput))
  ui.requestComposerInsert(sessionId, t("work.askAiFixPrompt", { tool: toolLabel, output: tailLines || t("shell.noOutput") }))
}
const INLINE_DIFF_PREVIEW_MAX = 6
const inlineDiffPreview = computed<{ lines: DiffLine[]; remaining: number } | undefined>(() => {
  const call = tool.value
  if (call === undefined || props.live || props.expanded || running.value || isError.value || call.category !== "edit") return undefined
  const isEdit = display.value?.labelKey === "tool.edit"
  const isWrite = display.value?.labelKey === "tool.write"
  let rawLines: DiffLine[] = []
  if (isEdit || (isWrite && call.result?.diff !== undefined)) {
    rawLines = diffLines(call.input, call.result?.diff)
  } else if (isWrite) {
    const content = inputString("content")
    if (content !== undefined && content !== "") {
      rawLines = content.replace(/\r\n?/g, "\n").split("\n").map((text, index) => ({ sign: "+" as const, text, newLine: index + 1 }))
    }
  }
  const changed = rawLines.filter((line) => line.sign === "+" || line.sign === "-")
  if (changed.length === 0) return undefined
  return {
    lines: changed.slice(0, INLINE_DIFF_PREVIEW_MAX),
    remaining: Math.max(0, changed.length - INLINE_DIFF_PREVIEW_MAX),
  }
})
const images = computed(() => props.live ? [] : (tool.value?.result?.images ?? []).map((key) => ({ key, url: toolImage(key) })))
const reviewReason = computed(() => tool.value?.review === undefined ? "" : localizeBackendText(t, tool.value.review.reason))
/** The opened call's code panel: deferred until expanded so collapsed rows skip diff/JSON work during streaming. */
const panel = computed(() => (props.live || !props.expanded || tool.value === undefined) ? undefined : toolPanel(tool.value, t))
const sections = computed<PanelSection[]>(() => {
  const own = panel.value?.sections ?? []
  const raw = liveRaw.value
  if (raw === "") return own
  const omitted = Math.max(0, raw.length - MAX_PANEL_CHARS)
  const live: PanelSection = {
    id: "live",
    label: t("work.liveOutput"),
    copy: liveText.value,
    body: "pre",
    ...(omitted > 0 ? { rawCopy: raw, omittedChars: omitted, omittedLines: raw.slice(0, omitted).split("\n").length } : {}),
  }
  return [...own, live]
})
const sharedSections = inject(EXPANDED_SECTIONS, undefined)
const localSections = ref<Record<string, boolean>>({})
function sectionExpanded(section: PanelSection): boolean {
  const map = sharedSections ?? localSections
  return map.value[sectionStateKey(props.item.id, section.id)] === true
}
function toggleSection(section: PanelSection): void {
  const map = sharedSections ?? localSections
  const key = sectionStateKey(props.item.id, section.id)
  map.value[key] = map.value[key] !== true
}
/** The section's full text once opened, otherwise its compact display summary. */
function displaySection(section: PanelSection): string {
  return sectionExpanded(section) && section.rawCopy !== undefined ? section.rawCopy : section.copy
}
const panelBox = ref<HTMLElement | null>(null)
/** Whether the command currently has live streaming output (foreground or backgrounded). */
const hasLiveStream = computed(() => commandSource.value !== undefined && liveText.value !== "")
/** An opened panel shows the end of the live output and follows it, until the reader scrolls up from the end. */
const following = ref(true)
async function follow(): Promise<void> {
  await nextTick()
  const box = panelBox.value
  if (box !== null && following.value && hasLiveStream.value) box.scrollTop = box.scrollHeight
}
function panelScrolled(): void {
  const box = panelBox.value
  if (box !== null) following.value = box.scrollHeight - box.scrollTop - box.clientHeight <= 24
}
function jumpToOutputBottom(): void {
  following.value = true
  void follow()
}
watch(panelBox, () => {
  following.value = true
  void follow()
})
watch(liveText, () => void follow())

const PRETTY_JSON_MAX = 100_000
const jsonSections = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {}
  for (const section of sections.value) {
    if (section.body !== "pre") continue
    const text = displaySection(section)
    if (text.length > PRETTY_JSON_MAX) continue
    const trimmed = text.trim()
    if (trimmed === "" || !/^[\[{]/.test(trimmed)) continue
    try {
      const parsed: unknown = JSON.parse(trimmed)
      if (parsed === null || typeof parsed !== "object") continue
      map[section.id] = JSON.stringify(parsed, null, 2) ?? text
    } catch {
    }
  }
  return map
})
const jsonRaw = ref<Record<string, boolean>>({})
function toggleJson(sectionId: string): void {
  jsonRaw.value = { ...jsonRaw.value, [sectionId]: jsonRaw.value[sectionId] !== true }
}
const qa = computed(() => panel.value?.qa ?? [])
/** The diff as shown: masking keeps the line breaks, so each line keeps its sign and number. */
const shownDiff = computed<DiffLine[]>(() => {
  const diff = panel.value?.diff ?? []
  const texts = shown.value(diff.map((line) => line.text).join("\n")).split("\n")
  return diff.map((line, index) => ({ ...line, text: texts[index] ?? line.text }))
})
const diffLanguage = computed(() => {
  const path = inputString("path") ?? fileTarget.value?.path
  return path === undefined ? undefined : fileLanguage(path)
})

/** An edit's `+N −N` line counts; an edit that failed changed nothing. */
const stats = computed(() => isError.value ? undefined : editStats(props.item))
/** A finished call's duration, or a running call's elapsed time once it reaches a second. */
const durationLabel = computed(() => {
  const call = tool.value
  if (call === undefined) return ""
  if (running.value) {
    if (call.startedAt === undefined || now === undefined) return ""
    const elapsed = now.value - call.startedAt
    if (elapsed < 1000) return ""
    return formatElapsedSeconds(Math.floor(elapsed / 1000) * 1000, locale?.value ?? "en")
  }
  const duration = call.durationMs
  if (duration === undefined || duration < 100) return ""
  return formatToolDuration(duration, locale?.value ?? "en")
})

const hasDetails = computed(() => liveRaw.value !== "" || (tool.value !== undefined && hasToolDetails(tool.value)))
/** A live running row can be clicked to unfold the group; a finished row only when it has details. */
const interactive = computed(() => props.live ? running.value || hasDetails.value : hasDetails.value)
const fullHeight = ref(false)
const panelFullHeight = computed(() => fullHeight.value)
function toggleFullHeight(): void { fullHeight.value = !fullHeight.value }
const sectionFilters = ref<Record<string, string>>({})
const openFilters = ref<Record<string, boolean>>({})
const FILTER_MIN_LINES = 15
function escapeSelector(value: string): string {
  if (typeof CSS !== "undefined" && typeof CSS.escape === "function") return CSS.escape(value)
  return value.replace(/["\\]/g, "\\$&")
}
watch(() => props.item.id, () => {
  fullHeight.value = false
  localSections.value = {}
  sectionFilters.value = {}
  openFilters.value = {}
  jsonRaw.value = {}
})

function shownSectionText(section: PanelSection): string {
  if (section.body === "pre" && jsonSections.value[section.id] !== undefined && jsonRaw.value[section.id] !== true) {
    return shown.value(jsonSections.value[section.id]!)
  }
  return shown.value(displaySection(section))
}

function sectionLineList(section: PanelSection): string[] {
  if (section.body === "lines") {
    if (sectionExpanded(section) && section.rawCopy !== undefined) return shown.value(section.rawCopy).split("\n")
    if (section.displayLines !== undefined) return section.displayLines.map((line) => shown.value(line.text))
  }
  return shownSectionText(section).split("\n")
}
const filterableSections = computed(() => new Set(sections.value
  .filter((section) => (section.body === "pre" || section.body === "lines") && sectionLineList(section).length > FILTER_MIN_LINES)
  .map((section) => section.id)))
function isFilterOpen(section: PanelSection): boolean {
  return openFilters.value[section.id] === true
}
function toggleFilter(section: PanelSection): void {
  const open = !isFilterOpen(section)
  openFilters.value = { ...openFilters.value, [section.id]: open }
  if (!open) {
    const { [section.id]: _, ...rest } = sectionFilters.value
    sectionFilters.value = rest
    return
  }
  void nextTick(() => {
    const input = panelBox.value?.querySelector<HTMLInputElement>(`[data-filter-section="${escapeSelector(section.id)}"]`)
    input?.focus()
  })
}
function onFilterKeydown(section: PanelSection, event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  event.preventDefault()
  event.stopPropagation()
  const current = sectionFilters.value[section.id] ?? ""
  if (current !== "") {
    sectionFilters.value = { ...sectionFilters.value, [section.id]: "" }
  } else {
    openFilters.value = { ...openFilters.value, [section.id]: false }
  }
}
const filteredSections = computed(() => {
  const map: Record<string, { total: number; rows: Array<{ number: string; text: string; omitted?: boolean }>; preText?: string }> = {}
  for (const section of sections.value) {
    if (!isFilterOpen(section)) continue
    const query = (sectionFilters.value[section.id] ?? "").trim().toLowerCase()
    const rawEntries: Array<{ number: string; text: string; omitted?: boolean }> = []
    if (section.body === "lines" && !sectionExpanded(section) && section.displayLines !== undefined) {
      section.displayLines.forEach((line, index) => {
        if (line.omitted === true) return
        rawEntries.push({ number: String(line.number ?? index + 1), text: stripAnsi(shown.value(line.text)) })
      })
    } else {
      sectionLineList(section).forEach((text, index) => {
        rawEntries.push({ number: String(index + 1), text: stripAnsi(text) })
      })
    }
    if (query === "") {
      map[section.id] = { total: rawEntries.length, rows: rawEntries }
    } else {
      const matched = rawEntries.filter((entry) => entry.text.toLowerCase().includes(query))
      map[section.id] = {
        total: rawEntries.length,
        rows: matched,
        ...(section.body === "pre" ? { preText: matched.map((entry) => entry.text).join("\n") } : {}),
      }
    }
  }
  return map
})

const copiedId = ref<string>()
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false
function clearCopyTimers(): void {
  clearTimeout(copiedTimer)
  clearTimeout(copiedToolTimer)
  copiedTimer = undefined
  copiedToolTimer = undefined
  copiedId.value = undefined
  copiedTool.value = undefined
}
onBeforeUnmount(() => {
  unmounted = true
  clearCopyTimers()
})
onDeactivated(clearCopyTimers)

/** Styled spans for command output carrying ANSI SGR codes; plain text keeps the plain path. */
function preSpans(section: PanelSection): AnsiSpan[] | undefined {
  if (section.body !== "pre" || (section.id !== "output" && section.id !== "live")) return undefined
  const text = shown.value(displaySection(section))
  return text.includes("\x1b") ? parseAnsi(text) : undefined
}
function lineSpans(line: string): AnsiSpan[] | undefined {
  return line.includes("\x1b") ? parseAnsi(line) : undefined
}

function quoteFenceFor(text: string): string {
  let maxRun = 0
  let run = 0
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 96) {
      run++
      if (run > maxRun) maxRun = run
    } else {
      run = 0
    }
  }
  return "`".repeat(Math.max(3, maxRun + 1))
}

function sectionQuoteText(section: PanelSection): string {
  if (isFilterOpen(section) && (sectionFilters.value[section.id] ?? "").trim() !== "") {
    const filtered = filteredSections.value[section.id]
    if (filtered !== undefined) {
      return section.body === "pre"
        ? (filtered.preText ?? "")
        : filtered.rows.map((entry) => entry.text).join("\n")
    }
  }
  const value = section.rawCopy ?? section.copy
  return section.id === "output" || section.id === "live" ? stripAnsi(value) : value
}

function canQuoteSection(section: PanelSection): boolean {
  return fileSession.value !== undefined && section.body !== "qa" && sectionQuoteText(section).trim() !== ""
}

function quoteSection(section: PanelSection): void {
  const sessionId = fileSession.value
  if (sessionId === undefined) return
  const raw = shown.value(sectionQuoteText(section)).trim()
  if (raw === "") return
  const MAX_QUOTE_CHARS = 6_000
  const body = raw.length <= MAX_QUOTE_CHARS ? raw : `${raw.slice(0, MAX_QUOTE_CHARS)}\n${t("work.quoteOutputTruncated")}`
  const fence = quoteFenceFor(body)
  const lang = section.body === "diff" ? "diff" : section.body === "command" ? "sh" : ""
  const heading = [label.value, shown.value(section.label)].filter(Boolean).join(" · ")
  ui.requestComposerInsert(sessionId, `${heading}:\n${fence}${lang}\n${body}\n${fence}`)
}

async function copy(section: PanelSection): Promise<void> {
  const value = section.rawCopy ?? section.copy
  const text = shown.value(section.id === "output" || section.id === "live" ? stripAnsi(value) : value)
  try {
    await copyText(text)
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
    return
  }
  copiedId.value = section.id
  clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => { copiedId.value = undefined }, 1500)
}
</script>

<template>
  <div class="timeline-work-item" :data-kind="item.kind === 'thinking' ? 'thinking' : item.category" :data-find-item="live ? undefined : item.id">
    <TimelineThinkingCard v-if="thinking" :item="thinking" :expanded="expanded" :live="live" :in-group="inGroup" @toggle="emit('toggle')" />
    <template v-else>
      <div class="timeline-work-item-row">
        <button
          type="button"
          class="timeline-work-item-toggle"
          :class="{ 'is-running': running, 'is-error': isError, 'is-static': !interactive }"
          :aria-expanded="interactive ? (!live && hasDetails ? expanded : false) : undefined"
          :tabindex="interactive ? undefined : -1"
          @click="interactive && emit('toggle')"
        >
          <span class="timeline-work-rail-node" aria-hidden="true">
            <span class="timeline-work-dot" :data-state="running ? 'running' : isError ? 'error' : 'done'" />
          </span>
          <span v-if="tool" class="timeline-work-item-summary" :title="[label, tool.primary && shown(tool.primary)].filter(Boolean).join(' ')">
            <span>{{ label }}</span><small v-if="tool.primary" data-find>{{ shown(tool.primary) }}</small>
          </span>
          <template v-if="stats">
            <span class="timeline-work-stat" data-tone="success">+{{ stats.added }}</span>
            <span v-if="stats.removed" class="timeline-work-stat" data-tone="danger">−{{ stats.removed }}</span>
          </template>
          <span v-if="commandExitCode !== undefined" class="ui-badge timeline-work-exit" data-size="sm" data-tone="danger" data-mono>{{ t("work.exitCode", { code: commandExitCode }) }}</span>
          <span v-if="durationLabel" class="timeline-work-duration">{{ durationLabel }}</span>
          <ChevronRight v-if="interactive" :size="14" class="timeline-work-chevron" :class="{ 'is-expanded': !live && expanded }" aria-hidden="true" />
        </button>
        <button v-if="delegateLive && !live" type="button" class="ui-button timeline-work-delegate-open" data-variant="ghost" data-size="xs" :title="shown(delegateLive.activity || t('members.openTranscript'))" @click.stop="openDelegateMember">
          <span v-if="delegateLive.running" class="status-dot" data-state="running" aria-hidden="true" />
          <span v-if="delegateLive.activity" class="timeline-work-delegate-activity">{{ shown(delegateLive.activity) }}</span>
          <span v-else>{{ t("members.openTranscript") }}</span>
          <span v-if="delegateLive.steps > 0" class="timeline-work-delegate-steps">{{ delegateLive.steps }}</span>
          <ChevronRight :size="12" aria-hidden="true" />
        </button>
        <button v-if="canAskAiFix" type="button" class="ui-icon-button timeline-work-open" :class="{ 'is-always-visible': isError }" data-variant="ghost" data-size="xs" :aria-label="t('work.askAiFix')" v-tooltip="t('work.askAiFix')" @click.stop="askAiToFix">
          <Wrench :size="12" aria-hidden="true" />
        </button>
        <button v-if="fileTarget && !live" type="button" class="ui-icon-button timeline-work-open" data-variant="ghost" data-size="xs" :aria-label="t('work.openFile')" v-tooltip="t('work.openFile')" @click.stop="openFile">
          <ExternalLink :size="12" aria-hidden="true" />
        </button>
        <button v-if="canOpenChanges" type="button" class="ui-icon-button timeline-work-open" data-variant="ghost" data-size="xs" :aria-label="t('work.openInChanges')" v-tooltip="t('work.openInChanges')" @click.stop="openInChanges">
          <FileDiff :size="12" aria-hidden="true" />
        </button>
        <button v-if="rerunCommand" type="button" class="ui-icon-button timeline-work-open" data-variant="ghost" data-size="xs" :disabled="sendingCommand" :aria-label="t('markdown.sendToTerminal')" v-tooltip="t('markdown.sendToTerminal')" @click.stop="sendToTerminal">
          <LoaderCircle v-if="sendingCommand" :size="12" class="is-spinning" aria-hidden="true" />
          <SquareTerminal v-else :size="12" aria-hidden="true" />
        </button>
        <button v-if="commandCopyText && !live" type="button" class="ui-icon-button timeline-work-open" data-variant="ghost" data-size="xs" :aria-label="t('work.copyCommand')" v-tooltip="t('work.copyCommand')" @click.stop="copyTool('command', commandCopyText)">
          <Check v-if="copiedTool === 'command'" aria-hidden="true" />
          <Copy v-else aria-hidden="true" />
        </button>
        <button v-if="fileCopyText && !live" type="button" class="ui-icon-button timeline-work-open" data-variant="ghost" data-size="xs" :aria-label="t('work.copyPath')" v-tooltip="t('work.copyPath')" @click.stop="copyTool('file', fileCopyText)">
          <Check v-if="copiedTool === 'file'" aria-hidden="true" />
          <Copy v-else aria-hidden="true" />
        </button>
      </div>
      <div v-if="commandTail.length" class="timeline-command-tail" aria-hidden="true"><span v-for="(line, index) in commandTail" :key="index"><span v-if="index === 0" class="timeline-tree-branch">⎿ </span><template v-for="(spans, spansIndex) in [lineSpans(line)]" :key="spansIndex"><template v-if="spans !== undefined"><span v-for="(span, piece) in spans" :key="piece" class="ansi-tone" :data-tone="span.tone" :class="{ 'is-bold': span.bold, 'is-dim': span.dim }">{{ span.text }}</span></template><template v-else>{{ line || " " }}</template></template></span></div>
      <p v-if="errorSummary" class="timeline-work-error-summary" :title="errorSummary" data-find><span class="timeline-tree-branch" aria-hidden="true">⎿</span><span>{{ errorSummary }}</span></p>
      <p v-else-if="resultSummary" class="timeline-work-result-summary" :title="resultSummary" data-find><span class="timeline-tree-branch" aria-hidden="true">⎿</span><span>{{ resultSummary }}</span></p>
      <button v-if="inlineDiffPreview && interactive" type="button" class="timeline-inline-diff" :aria-label="t('work.inlineDiffExpand')" @click="emit('toggle')">
        <span v-for="(line, index) in inlineDiffPreview.lines" :key="index" class="timeline-inline-diff-line" :data-kind="line.sign === '+' ? 'add' : 'remove'">
          <span class="timeline-inline-diff-sign" aria-hidden="true">{{ line.sign === "+" ? "+" : "−" }}</span>
          <span class="timeline-inline-diff-text" data-find>{{ shown(line.text) || " " }}</span>
        </span>
        <span v-if="inlineDiffPreview.remaining > 0" class="timeline-inline-diff-more">{{ t("work.inlineDiffMore", { count: inlineDiffPreview.remaining }, inlineDiffPreview.remaining) }}</span>
      </button>
      <button v-if="movable" type="button" class="timeline-command-move" :disabled="moving" v-tooltip="t('work.moveToBackgroundHint')" @click="moveToBackground">{{ t("work.moveToBackground") }}<kbd v-if="moveKeys" class="ui-kbd">{{ moveKeys }}</kbd></button>
      <p v-if="tool?.review && !live" class="timeline-work-review" :title="shown(reviewReason)">{{ t(tool.review.blocked ? "work.autoBlocked" : "work.autoApproved", { reason: shown(reviewReason) }) }}</p>
      <div v-if="images.length" class="timeline-work-images">
        <template v-for="image in images" :key="image.key">
          <button v-if="image.url" type="button" class="timeline-work-image" :aria-label="t('message.viewImage')" aria-haspopup="dialog" @click="emit('openImage', image.url)">
            <img :src="image.url" :alt="t('message.image')" decoding="async" draggable="false">
          </button>
          <span v-else class="timeline-work-image is-gone">{{ t("work.imageGone") }}</span>
        </template>
      </div>

      <div v-if="!live && expanded && hasDetails" class="timeline-work-item-details">
        <div ref="panelBox" class="tool-panel" :class="{ 'is-full-height': panelFullHeight, 'is-nowrap': !outputWrap, 'is-diff-only': isDiffOnly }" @scroll.passive="panelScrolled">
          <template v-for="(section, index) in sections" :key="section.id">
            <div class="tool-panel-label">
              <span :title="shown(section.label)">{{ shown(section.label) }}</span>
              <span class="tool-panel-label-actions">
                <button v-if="index === 0" type="button" class="ui-icon-button tool-panel-wrap-toggle" data-variant="ghost" data-size="xs" :aria-pressed="outputWrap" :aria-label="t(outputWrap ? 'work.unwrapLines' : 'work.wrapLines')" v-tooltip="t(outputWrap ? 'work.unwrapLines' : 'work.wrapLines')" @click="toggleOutputWrap">
                  <WrapText :size="12" aria-hidden="true" />
                </button>
                <button v-if="jsonSections[section.id] !== undefined" type="button" class="ui-button tool-panel-json-toggle" data-variant="ghost" data-size="xs" :aria-pressed="jsonRaw[section.id] === true" :aria-label="t(jsonRaw[section.id] === true ? 'work.showPrettyJson' : 'work.showRawJson')" v-tooltip="t(jsonRaw[section.id] === true ? 'work.showPrettyJson' : 'work.showRawJson')" @click="toggleJson(section.id)">
                  {{ t(jsonRaw[section.id] === true ? "work.jsonRaw" : "work.jsonPretty") }}
                </button>
                <button v-if="filterableSections.has(section.id)" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="isFilterOpen(section)" :aria-label="t('work.filterOutput')" v-tooltip="t('work.filterOutput')" @click="toggleFilter(section)">
                  <Search :size="12" aria-hidden="true" />
                </button>
                <button v-if="section.path !== undefined && fileSession !== undefined" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('work.openFile')" v-tooltip="t('work.openFile')" @click="openSectionFile(section.path)">
                  <ExternalLink :size="12" aria-hidden="true" />
                </button>
                <button v-if="index === 0" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t(panelFullHeight ? 'work.toolCompactHeight' : 'work.toolFullHeight')" v-tooltip="t(panelFullHeight ? 'work.toolCompactHeight' : 'work.toolFullHeight')" @click="toggleFullHeight">
                  <Minimize2 v-if="panelFullHeight" aria-hidden="true" />
                  <Maximize2 v-else aria-hidden="true" />
                </button>
                <button v-if="canQuoteSection(section)" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('work.quoteOutput')" v-tooltip="t('work.quoteOutput')" @click="quoteSection(section)">
                  <MessageSquarePlus :size="12" aria-hidden="true" />
                </button>
                <button type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="copy(section)">
                  <Check v-if="copiedId === section.id" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ t(copiedId === section.id ? "timeline.copied" : "timeline.copy") }}
                </button>
              </span>
            </div>
            <div v-if="filterableSections.has(section.id) && isFilterOpen(section)" class="tool-panel-filter">
              <div class="ui-field-wrap">
                <Search :size="12" aria-hidden="true" />
                <input v-model="sectionFilters[section.id]" class="ui-field" data-size="xs" :data-filter-section="section.id" type="search" :placeholder="t('work.filterPlaceholder')" :aria-label="t('work.filterPlaceholder')" @keydown="onFilterKeydown(section, $event)">
              </div>
              <span v-if="filteredSections[section.id]" class="tool-panel-filter-count">{{ t("work.filterCount", { shown: filteredSections[section.id]!.rows.length, total: filteredSections[section.id]!.total }) }}</span>
              <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="toggleFilter(section)">
                <X aria-hidden="true" />
              </button>
            </div>
            <div v-if="(section.omittedChars ?? 0) > 0" class="tool-panel-omitted">
              <span class="tool-panel-omitted-text">{{ t("work.outputOmittedBar", { chars: section.omittedChars, lines: section.omittedLines ?? 0 }) }}</span>
              <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :aria-expanded="sectionExpanded(section)" @click="toggleSection(section)">
                {{ t(sectionExpanded(section) ? "work.outputShowLess" : "work.outputShowAll") }}
              </button>
            </div>
            <div v-if="section.body === 'command'" class="tool-panel-code">
              <div class="is-strong" data-find><span class="is-muted" aria-hidden="true">$</span> {{ shown(section.copy) }}</div>
              <div v-if="inputString('cwd')" class="is-faint">  cwd: {{ shown(inputString("cwd") ?? "") }}</div>
            </div>
            <div v-else-if="section.body === 'search'" class="tool-panel-code">
              <div class="is-strong" data-find>{{ shown(displaySection(section)) }}</div>
              <div v-if="inputString('pattern') && inputString('path')" class="is-faint">  path: {{ shown(inputString("path") ?? "") }}</div>
            </div>
            <DiffLines v-else-if="section.body === 'diff'" :lines="shownDiff" :lang="diffLanguage" numbered data-find view-switch :jumpable="fileTarget !== undefined" @jump="jumpToFileLine" />
            <div v-else-if="section.body === 'lines'" class="tool-panel-lines" data-find>
              <template v-if="isFilterOpen(section) && (sectionFilters[section.id] ?? '').trim() !== ''">
                <template v-for="(entry, index) in filteredSections[section.id]?.rows ?? []" :key="index">
                  <span class="tool-panel-line-number" aria-hidden="true">{{ entry.number }}</span><span class="tool-panel-line" :class="{ 'is-omitted': entry.omitted }">{{ entry.text }}</span>
                </template>
                <span v-if="(filteredSections[section.id]?.rows.length ?? 0) === 0" class="tool-panel-filter-empty">{{ t("work.filterEmpty") }}</span>
              </template>
              <template v-else-if="sectionExpanded(section) && section.rawCopy !== undefined">
                <template v-for="(line, index) in shown(section.rawCopy).split('\n')" :key="index">
                  <span class="tool-panel-line-number" aria-hidden="true">{{ index + 1 }}</span><span class="tool-panel-line">{{ line }}</span>
                </template>
              </template>
              <template v-else-if="section.displayLines !== undefined">
                <template v-for="(line, index) in section.displayLines" :key="index">
                  <span class="tool-panel-line-number" aria-hidden="true">{{ line.omitted ? '' : line.number ?? index + 1 }}</span><span class="tool-panel-line" :class="{ 'is-omitted': line.omitted }">{{ shown(line.text) }}</span>
                </template>
              </template>
              <template v-else>
                <template v-for="(line, index) in shown(displaySection(section)).split('\n')" :key="index">
                  <span class="tool-panel-line-number" aria-hidden="true">{{ index + 1 }}</span><span class="tool-panel-line">{{ line }}</span>
                </template>
              </template>
            </div>
            <dl v-else-if="section.body === 'qa'" class="tool-panel-qa" data-find>
              <template v-for="(pair, index) in qa" :key="index"><dt>{{ shown(pair.question) }}</dt><dd v-if="pair.answer">{{ shown(pair.answer) }}</dd></template>
            </dl>
            <pre v-else class="tool-panel-pre" :class="{ 'is-error': isError && section.id === 'output' }" data-find><template v-if="isFilterOpen(section) && filteredSections[section.id]?.preText !== undefined"><template v-if="filteredSections[section.id]!.preText !== ''">{{ filteredSections[section.id]!.preText }}</template><span v-else class="tool-panel-filter-empty">{{ t("work.filterEmpty") }}</span></template><template v-else-if="jsonSections[section.id] !== undefined && jsonRaw[section.id] !== true">{{ shown(jsonSections[section.id]!) }}</template><template v-else v-for="(spans, spansIndex) in [preSpans(section)]" :key="spansIndex"><template v-if="spans !== undefined"><span v-for="(span, piece) in spans" :key="piece" class="ansi-tone" :data-tone="span.tone" :class="{ 'is-bold': span.bold, 'is-dim': span.dim }">{{ span.text }}</span></template><template v-else>{{ shown(displaySection(section)) }}</template></template></pre>
          </template>
        </div>
        <button v-if="hasLiveStream && !following" type="button" class="work-follow-pill" :aria-label="t('work.followOutput')" @click="jumpToOutputBottom">
          <ArrowDown :size="12" aria-hidden="true" />{{ t("work.followOutput") }}
        </button>
      </div>
    </template>
  </div>
</template>

<style scoped>
.timeline-work-item-row { display: flex; min-width: 0; align-items: center; gap: var(--space-1); }
.timeline-work-item-row > .timeline-work-item-toggle { flex: 1 1 auto; width: auto; }
.timeline-work-open { flex: none; width: 22px; height: 22px; color: var(--muted-foreground); opacity: 0; transition: opacity var(--duration-hover) ease; }
.timeline-work-open.is-always-visible { opacity: 1; color: var(--danger); }
.timeline-work-item-row:is(:hover, :focus-within) .timeline-work-open { opacity: 1; }
.timeline-work-error-summary,
.timeline-work-result-summary { display: flex; min-width: 0; align-items: baseline; gap: 6px; margin: 1px 0 2px; padding-left: 6px; font-family: var(--font-mono); font-size: var(--text-xs); line-height: var(--leading-snug); }
.timeline-work-error-summary { color: var(--danger); }
.timeline-work-result-summary { color: var(--muted-foreground); }
.timeline-work-error-summary > span:last-child,
.timeline-work-result-summary > span:last-child { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.timeline-tree-branch { flex: none; color: color-mix(in oklab, var(--muted-foreground) 65%, transparent); font-family: var(--font-mono); user-select: none; }
.timeline-work-error-summary > .timeline-tree-branch { color: color-mix(in oklab, var(--danger) 65%, transparent); }
.timeline-inline-diff { display: grid; width: calc(100% - 18px); margin: 3px 0 4px 18px; padding: 4px 0; overflow: hidden; border: 1px solid color-mix(in oklab, var(--border) 82%, transparent); border-radius: var(--control-md-radius); background: var(--card); color: var(--foreground); font: var(--text-xs)/1.45 var(--font-mono); text-align: left; cursor: pointer; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease; }
.timeline-inline-diff:hover { border-color: color-mix(in oklab, var(--primary) 42%, var(--border)); }
.timeline-inline-diff:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.timeline-inline-diff-line { display: flex; min-width: 0; align-items: baseline; gap: 6px; padding: 0 8px; }
.timeline-inline-diff-line[data-kind="add"] { background: color-mix(in oklab, var(--success) 10%, transparent); }
.timeline-inline-diff-line[data-kind="remove"] { background: color-mix(in oklab, var(--danger) 10%, transparent); }
.timeline-inline-diff-sign { flex: none; width: 10px; font-weight: var(--weight-medium); user-select: none; }
.timeline-inline-diff-line[data-kind="add"] > .timeline-inline-diff-sign { color: var(--success); }
.timeline-inline-diff-line[data-kind="remove"] > .timeline-inline-diff-sign { color: var(--danger); }
.timeline-inline-diff-text { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: pre; color: color-mix(in oklab, var(--foreground) 88%, transparent); }
.timeline-inline-diff-more { padding: 2px 8px 0 24px; color: var(--muted-foreground); font-family: var(--font-sans); font-size: var(--text-2xs); }
.timeline-work-delegate-open { flex: none; max-width: 220px; gap: 4px; color: var(--primary-ink); font-size: var(--text-xs); }
.timeline-work-delegate-open > .status-dot { border: 0; }
.timeline-work-delegate-activity { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.timeline-work-delegate-steps { flex: none; padding: 0 4px; border-radius: var(--radius-pill); background: var(--primary-soft); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
@media (hover: none) {
  .timeline-work-open { opacity: 1; }
}
.timeline-work-duration { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.timeline-work-images { display: flex; flex-wrap: wrap; gap: var(--space-1); margin: var(--space-1) 0; padding-left: calc(14px + var(--space-2)); }
.timeline-work-image { display: block; height: 72px; padding: 0; overflow: hidden; border: 1px solid var(--border); border-radius: var(--control-sm-radius); background: var(--muted); cursor: zoom-in; }
.timeline-work-image:focus-visible { box-shadow: var(--focus-ring); }
.timeline-work-image img { display: block; width: auto; max-width: 160px; height: 100%; object-fit: cover; }
.timeline-work-image.is-gone { display: inline-flex; align-items: center; padding: 0 var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); cursor: default; }
.timeline-work-review { margin: 0; padding-left: calc(14px + var(--space-2)); overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.timeline-work-item-details { position: relative; }
/* Code panel: a bordered card that scrolls at 240px; each section opens with a
   sticky muted label bar (mono label, ghost Copy). */
.tool-panel { max-height: 240px; margin-top: var(--space-1); overflow: auto; isolation: isolate; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); }
.tool-panel.is-diff-only { border-color: color-mix(in oklab, var(--border) 82%, transparent); }
.tool-panel.is-diff-only > .tool-panel-label { height: 28px; border-bottom-color: color-mix(in oklab, var(--border) 68%, transparent); background: transparent; }
.tool-panel.is-diff-only > .tool-panel-label .tool-panel-label-actions { opacity: .6; transition: opacity var(--duration-fast) ease; }
.tool-panel.is-diff-only:is(:hover, :focus-within) > .tool-panel-label .tool-panel-label-actions { opacity: 1; }
.tool-panel.is-full-height { max-height: min(65vh, 680px); }
.tool-panel.is-nowrap :is(.tool-panel-code, .tool-panel-pre, .tool-panel-line) { white-space: pre; overflow-wrap: normal; }
.tool-panel.is-nowrap .tool-panel-lines { width: max-content; min-width: 100%; }
.tool-panel-label { position: sticky; z-index: var(--z-sticky); top: 0; display: flex; height: var(--control-md); align-items: center; justify-content: space-between; gap: var(--space-2); padding: 0 var(--space-1) 0 var(--space-3); border-bottom: 1px solid var(--border); background: var(--muted); color: var(--muted-foreground); }
.tool-panel-label-actions { display: flex; flex: none; align-items: center; gap: var(--space-1); }
.tool-panel-label-actions .ui-icon-button[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.tool-panel-json-toggle { font-family: var(--font-mono); font-size: var(--text-2xs); }
.tool-panel-label:not(:first-child) { border-top: 1px solid var(--border); }
.tool-panel-label > span { min-width: 0; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.tool-panel-omitted { display: flex; min-width: 0; align-items: center; justify-content: space-between; gap: var(--space-2); padding: var(--space-1) var(--space-2) var(--space-1) var(--space-3); border-bottom: 1px solid color-mix(in oklab, var(--primary) 18%, var(--border)); background: color-mix(in oklab, var(--primary) 7%, var(--card)); color: var(--primary-ink); font-size: var(--text-xs); }
.tool-panel-omitted-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-variant-numeric: tabular-nums; }
.tool-panel-omitted .ui-button { flex: none; color: var(--primary-ink); }
.tool-panel-code, .tool-panel-pre { margin: 0; padding: var(--space-2) var(--space-3); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.tool-panel-code .is-strong { color: color-mix(in oklab, var(--foreground) 90%, transparent); }
.tool-panel-code .is-muted { color: var(--muted-foreground); }
.tool-panel-qa { display: grid; gap: var(--space-1); margin: 0; padding: var(--space-2) var(--space-3); font-size: var(--text-sm); line-height: var(--leading-relaxed); }
.tool-panel-qa dt { color: var(--muted-foreground); }
.tool-panel-qa dd { margin: 0 0 var(--space-1); color: var(--foreground); }
.tool-panel-qa dd:last-child { margin-bottom: 0; }
.tool-panel-code .is-faint { color: var(--muted-foreground); }
.tool-panel-pre { color: color-mix(in oklab, var(--foreground) 80%, transparent); }
.tool-panel-pre.is-error { color: var(--danger); }
.tool-panel-lines { display: grid; grid-template-columns: max-content minmax(0, 1fr); column-gap: var(--space-3); padding: var(--space-2) var(--space-3); font: var(--text-sm)/var(--leading-mono) var(--font-mono); }
.tool-panel-line-number { color: var(--muted-foreground); text-align: right; user-select: none; }
.tool-panel-line { color: color-mix(in oklab, var(--foreground) 80%, transparent); white-space: pre-wrap; overflow-wrap: anywhere; }
.tool-panel-line.is-omitted { color: var(--muted-foreground); font-style: italic; }
.tool-panel-filter { display: flex; align-items: center; gap: var(--space-1); padding: var(--space-1) var(--space-2); border-bottom: 1px solid var(--border); background: var(--card); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.tool-panel-filter > .ui-field-wrap { min-width: 0; flex: 1; }
.tool-panel-filter-count { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.tool-panel-filter-empty { grid-column: 1 / -1; color: var(--muted-foreground); font-size: var(--text-xs); }
.work-follow-pill { position: absolute; right: var(--space-2); bottom: var(--space-2); z-index: 2; display: inline-flex; height: 22px; align-items: center; justify-content: center; gap: 4px; padding: 0 9px; border: 1px solid color-mix(in oklab, var(--primary) 35%, var(--border)); border-radius: var(--radius-pill); background: var(--card); color: var(--primary-ink); font: inherit; font-size: var(--text-2xs); font-weight: var(--weight-medium); line-height: 1.15; white-space: nowrap; cursor: pointer; box-shadow: var(--shadow-xs); animation: ui-rise-in var(--duration-fast) var(--ease-spring) both; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.work-follow-pill:hover { border-color: var(--primary); background: var(--primary-soft); }
.work-follow-pill:active { transform: scale(.96); }
.work-follow-pill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
@media (prefers-reduced-motion: reduce) {
  .timeline-work-open, .work-follow-pill, .timeline-inline-diff { transition: none; }
  .work-follow-pill:active { transform: none; }
  .tool-panel-filter, .work-follow-pill { animation: none; }
}
</style>
