<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId, watch, type Component } from "vue"
import { useRoute, useRouter, type RouteLocationRaw } from "vue-router"
import { useI18n } from "vue-i18n"
import { BookOpen, CalendarClock, Check, CheckCheck, CodeXml, Columns2, CornerDownLeft, FileText, Folder, Hash, LoaderCircle, MessageSquare, MessageSquarePlus, Pin, PinOff, X } from "lucide-vue-next"
import { useSessionState, type SessionState } from "../features/sidebar/session-state"
import { sessionName, useSessionsStore } from "../stores/sessions"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { useFilesStore } from "../stores/files"
import { useGitStore } from "../stores/git"
import { useModelsStore } from "../stores/models"
import { usePanesStore } from "../stores/panes"
import { useToastStore } from "../stores/toast"
import { useUiStore, type Pane } from "../stores/ui"
import { sessionChanges, workspacePath } from "../features/panes/changes/session-changes"
import { fileChangeKind, fileChangePath } from "../features/session/transcript/tool-display"
import { fileLink } from "../mentions"
import { canChooseWorkspace, openSessionWindow } from "../desktop"
import type { FileCandidate, SessionChapter, SessionPrompt, SessionSearchHit, SessionSummary } from "../rpc/protocol"
import { readSessionSearch } from "../rpc/read"
import { readScheduleJobs, type ScheduleJob } from "../rpc/schedule"
import { usePaletteActions, type PaletteAction } from "./palette-actions"
import { shortcutContext, type ShortcutCommand } from "./shortcuts"
import { useMinuteClock } from "../features/session/transcript/minute-clock"
import { formatRelativeTimeShort } from "../features/session/transcript/timeline-time"
import { formatTokens, formatUsd } from "../features/session/composer/usage-format"
import { sessionContextPressure, sessionEstimatedCost } from "../features/sidebar/session-metrics"
import { onStoredElsewhere } from "../stores/storage-sync"
import { useDialogImeGuard } from "../components/dialog-ime"
import { fuzzyMatch, fuzzySegments } from "../fuzzy-match"
import { useSecretMask } from "../secret-mask"

/**
 * ⌘K: the switcher and command palette. It finds Sessions, message text, folders and schedules, and
 * runs actions (Claude Code desktop's command palette): the shell's commands, the pane's `/` commands,
 * the preferences and the Settings pages. A leading `>` searches the actions alone, as in VS Code.
 */
const props = defineProps<{
  /** The pane the operator is in, whose composer's commands the actions list. */
  pane: Pane
  /** Runs a command of the shortcut table, or with `dry` says whether it would do anything here. */
  command: (command: ShortcutCommand, dry: boolean) => boolean
}>()

type Category = "all" | "attention" | "sessions" | "messages" | "workspaces" | "schedules" | "actions"
/** A row opens a page (`to`) or runs an action (`run`). */
type Row = {
  key: string
  icon: Component
  label: string
  to?: RouteLocationRaw
  run?: () => void
  secondary?: string
  snippet?: string
  sessionId?: string
  state?: SessionState
  keys?: string
  meta?: string
  branch?: string
  time?: string
  current?: boolean
  keepsDrawer?: boolean
  fileEntry?: true
  altRun?: () => void
  badges?: Array<{ label: string; tone?: "primary" | "success" | "warning" | "danger"; title?: string; mono?: boolean }>
}

const LIMIT = 50
const RECENT_LIMIT = 8
/** How many actions "All" shows among the other results; the Actions category shows every match. */
const ACTION_LIMIT = 8
const RECENT_COMMANDS_KEY = "lacus-web.switcher.recentCommands.v1"
const RECENT_COMMANDS_LIMIT = 5
function readRecentCommands(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(RECENT_COMMANDS_KEY) ?? "[]")
    if (!Array.isArray(value)) return []
    return value.filter((item): item is string => typeof item === "string" && item !== "").slice(0, RECENT_COMMANDS_LIMIT)
  } catch {
    return []
  }
}
const { t, locale } = useI18n()
const shown = useSecretMask()
const route = useRoute()
const router = useRouter()
const sessions = useSessionsStore()
const chat = useChatStore()
const connection = useConnectionStore()
const filesStore = useFilesStore()
const git = useGitStore()
const models = useModelsStore()
const panes = usePanesStore()
const toast = useToastStore()
const ui = useUiStore()
const ime = useDialogImeGuard()
const desktop = canChooseWorkspace
const mac = shortcutContext().mac
const altKey = mac ? "⌥" : "Alt+"
const shiftKey = mac ? "⇧" : "Shift+"
const stateOf = useSessionState()
const nowMs = useMinuteClock()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const field = ref<HTMLInputElement>()
const query = ref("")
const category = ref<Category>("all")
const activeKey = ref<string>()
const matches = ref<SessionSearchHit[]>([])
const searchedFiles = ref<FileCandidate[]>([])
const sessionPrompts = ref<{ sessionId: string; prompts: readonly SessionPrompt[]; chapters: readonly SessionChapter[] }>()
const fileSearching = ref(false)
const fileSearchError = ref(false)
const jobs = ref<ScheduleJob[]>([])
const searching = ref(false)
const searchError = ref(false)
const loadingJobs = ref(false)
const jobsError = ref(false)
const recentCommandKeys = ref<string[]>(readRecentCommands())
let inFlight: Promise<SessionSearchHit[]> | undefined
const bodySearch = computed(() => connection.supports("session.search"))
const scheduleSearch = computed(() => connection.supports("schedule.list"))
const actionGroups = usePaletteActions({ pane: () => props.pane, command: (command, dry) => props.command(command, dry) })
const actionIndex = computed(() => new Map(actionGroups.value.flatMap((group) => group.rows).map((action) => [action.key, action])))
const recentCommandRows = computed<Row[]>(() => {
  const terms = words.value
  return recentCommandKeys.value.flatMap((key) => {
    const action = actionIndex.value.get(key)
    if (action === undefined) return []
    if (terms.length > 0 && !matched(action.label, action.meta, action.aliases, action.keywords)) return []
    return [action]
  })
})
/** A leading `>` searches the actions alone, whatever the category. */
const actionMode = computed(() => query.value.trimStart().startsWith(">"))
const scope = computed<Category>(() => actionMode.value ? "actions" : category.value)
const queryText = computed(() => (actionMode.value ? query.value.trimStart().slice(1) : query.value).trim())
const words = computed(() => queryText.value.toLocaleLowerCase().split(/\s+/).filter(Boolean))

const searchesMessages = computed(() => bodySearch.value && (scope.value === "all" || scope.value === "messages"))
const routeSessionId = computed(() => typeof route.params.sessionId === "string" ? route.params.sessionId : undefined)
const current = computed(() => props.pane === "split" ? (ui.visibleSplitSessionId ?? routeSessionId.value) : routeSessionId.value)
const canPrefixedSearch = computed(() => route.name === "chat-session" && current.value !== undefined)
const filePrefixed = computed(() => canPrefixedSearch.value && query.value.trimStart().startsWith("@"))
const turnPrefixed = computed(() => canPrefixedSearch.value && query.value.trimStart().startsWith("#"))
const filePrefixText = computed(() => filePrefixed.value ? query.value.trimStart().slice(1).trim() : "")
const turnPrefixText = computed(() => turnPrefixed.value ? query.value.trimStart().slice(1).trim() : "")
const prefixed = computed(() => filePrefixed.value || turnPrefixed.value)
const activePrefix = computed<">" | "@" | "#" | undefined>(() => actionMode.value ? ">" : filePrefixed.value ? "@" : turnPrefixed.value ? "#" : undefined)
const activePrefixLabel = computed(() => activePrefix.value === ">" ? t("switcher.prefixCommands") : activePrefix.value === "@" ? t("switcher.prefixFiles") : activePrefix.value === "#" ? t("switcher.prefixTurns") : "")
const searchesSchedules = computed(() => scheduleSearch.value && !prefixed.value && (scope.value === "schedules" || scope.value === "all" && queryText.value !== ""))
const highlightTerms = computed(() => filePrefixed.value || turnPrefixed.value
  ? (filePrefixed.value ? filePrefixText.value : turnPrefixText.value).toLocaleLowerCase().split(/\s+/).filter(Boolean)
  : words.value)
type SessionFileEntry = { sessionId: string; path: string; relative: string; open: boolean; changed: boolean; active: boolean }
const sessionFiles = computed<SessionFileEntry[]>(() => {
  if (!ui.switcherOpen) return []
  const sessionId = current.value
  if (sessionId === undefined) return []
  const cwd = sessions.byId.get(sessionId)?.cwd
  const entries = new Map<string, SessionFileEntry>()
  const add = (entry: SessionFileEntry): void => {
    if (entry.relative === "") return
    const existing = entries.get(entry.path)
    if (existing === undefined) {
      entries.set(entry.path, entry)
      return
    }
    if (entry.open) existing.open = true
    if (entry.changed) existing.changed = true
    if (entry.active) existing.active = true
  }
  const active = filesStore.active[sessionId]
  for (const file of filesStore.bySession[sessionId] ?? []) {
    const relative = (file.view?.relativePath ?? (cwd === undefined ? file.path : workspacePath(file.path, cwd))).replace(/^\.\//, "")
    add({ sessionId, path: file.path, relative, open: true, changed: false, active: file.path === active })
  }
  const view = chat.views[sessionId]
  if (cwd !== undefined && view !== undefined) {
    const root = cwd.replace(/\/+$/, "")
    for (const file of sessionChanges(view.structuralRows ?? view.rows, cwd)) {
      const relative = workspacePath(file.path, cwd).replace(/^\.\//, "")
      const path = file.path.startsWith("/") ? file.path : root === "" ? relative : `${root}/${relative}`
      add({ sessionId, path, relative, open: false, changed: true, active: false })
    }
  }
  return [...entries.values()].sort((left, right) =>
    Number(right.active) - Number(left.active)
    || Number(right.open) - Number(left.open)
    || Number(right.changed) - Number(left.changed)
    || left.relative.localeCompare(right.relative))
})
const fileSearchEntries = computed<SessionFileEntry[]>(() => {
  const sessionId = current.value
  if (sessionId === undefined) return []
  const root = (sessions.byId.get(sessionId)?.cwd ?? "").replace(/\/+$/, "")
  const q = filePrefixText.value
  const entries = new Map<string, SessionFileEntry>()
  const add = (entry: SessionFileEntry): void => {
    if (entry.relative === "") return
    const existing = entries.get(entry.path)
    if (existing === undefined) {
      entries.set(entry.path, entry)
      return
    }
    if (entry.open) existing.open = true
    if (entry.changed) existing.changed = true
    if (entry.active) existing.active = true
  }
  for (const entry of sessionFiles.value) add({ ...entry })
  for (const candidate of searchedFiles.value) {
    if (candidate.dir) continue
    const relative = candidate.relativePath.replace(/\\/g, "/").replace(/^(?:\.\/)+/, "")
    const path = candidate.absolutePath !== "" ? candidate.absolutePath : root === "" ? relative : `${root}/${relative}`
    add({ sessionId, path, relative, open: false, changed: false, active: false })
  }
  const scored: Array<{ entry: SessionFileEntry; score: number }> = []
  for (const entry of entries.values()) {
    if (q === "") {
      scored.push({ entry, score: 0 })
      continue
    }
    const hit = fuzzyMatch(q, entry.relative) ?? fuzzyMatch(q, entry.path)
    if (hit !== null) scored.push({ entry, score: hit.score })
  }
  return scored
    .sort((left, right) =>
      right.score - left.score
      || Number(right.entry.active) - Number(left.entry.active)
      || Number(right.entry.open) - Number(left.entry.open)
      || Number(right.entry.changed) - Number(left.entry.changed)
      || left.entry.relative.localeCompare(right.entry.relative))
    .map((item) => item.entry)
})
type TurnSearchEntry = { key: string; sequence: number; preview: string; chapter: boolean; error: boolean; changes: number }
function oneLine(value: unknown): string {
  return typeof value === "string" ? value.replace(/\s+/g, " ").trim() : ""
}
function previewText(text: string): string {
  return shown.value(oneLine(text)).slice(0, 160)
}
const turnSearchEntries = computed<TurnSearchEntry[]>(() => {
  if (!ui.switcherOpen) return []
  const sessionId = current.value
  const view = sessionId === undefined ? undefined : chat.views[sessionId]
  const rows = view?.structuralRows ?? view?.rows
  if (rows === undefined) return []
  const entries: TurnSearchEntry[] = []
  let turn: TurnSearchEntry | undefined
  let changed = new Set<string>()
  const finishTurn = (): void => {
    if (turn !== undefined) turn.changes = changed.size
  }
  for (const row of rows) {
    if (row.kind === "user") {
      finishTurn()
      turn = { key: `turn:${row.sequence}`, sequence: row.sequence, preview: previewText(row.text), chapter: false, error: false, changes: 0 }
      entries.push(turn)
      changed = new Set<string>()
      continue
    }
    if (row.kind === "tool" && row.name === "mark_chapter" && row.result?.isError !== true) {
      const title = oneLine(row.input.title)
      if (title !== "" && row.sequence !== undefined) {
        const summary = oneLine(row.input.summary)
        entries.push({ key: `chapter:${row.sequence}`, sequence: row.sequence, preview: summary === "" ? title : `${title} — ${summary}`, chapter: true, error: false, changes: 0 })
      }
      continue
    }
    if (turn === undefined) continue
    if (row.kind === "error") turn.error = true
    else if (row.kind === "turn-summary" && row.outcome === "failed") turn.error = true
    else if (row.kind === "tool") {
      if (row.result?.isError === true) turn.error = true
      if (fileChangeKind(row.name) !== undefined && row.result !== undefined && row.result.isError !== true) {
        const declared = row.result.filesWritten ?? []
        if (declared.length > 0) for (const path of declared) changed.add(path)
        else {
          const path = fileChangePath(row.input)
          if (path !== undefined && path !== "") changed.add(path)
        }
      }
    }
  }
  finishTurn()
  // Merge unloaded earlier turns & chapters from `session.prompts` so `#` can jump across the whole session.
  const remote = sessionPrompts.value?.sessionId === sessionId ? sessionPrompts.value : undefined
  if (remote !== undefined) {
    const knownSeq = new Set(entries.map((entry) => `${entry.chapter ? "c" : "t"}:${entry.sequence}`))
    for (const prompt of remote.prompts) {
      if (knownSeq.has(`t:${prompt.sequence}`)) continue
      entries.push({ key: `turn:${prompt.sequence}`, sequence: prompt.sequence, preview: previewText(prompt.preview), chapter: false, error: false, changes: 0 })
    }
    for (const chapter of remote.chapters) {
      if (knownSeq.has(`c:${chapter.sequence}`)) continue
      const title = oneLine(chapter.title)
      const summary = oneLine(chapter.summary ?? "")
      entries.push({ key: `chapter:${chapter.sequence}`, sequence: chapter.sequence, preview: summary === "" ? title : `${title} — ${summary}`, chapter: true, error: false, changes: 0 })
    }
    entries.sort((left, right) => left.sequence - right.sequence || Number(left.chapter) - Number(right.chapter))
  }
  return entries
})
const turnRows = computed<Row[]>(() => {
  const sessionId = current.value
  if (sessionId === undefined) return []
  const q = turnPrefixText.value
  return turnSearchEntries.value
    .filter((entry) => q === "" || fuzzyMatch(q, `#${entry.sequence} ${entry.preview}`) !== null)
    .slice(0, LIMIT)
    .map((entry) => {
      const badges: Array<{ label: string; tone?: "primary" | "success" | "warning" | "danger" }> = []
      if (entry.chapter) badges.push({ label: t("switcher.chapter"), tone: "primary" })
      if (entry.error) badges.push({ label: t("switcher.turnError"), tone: "danger" })
      if (!entry.chapter && entry.changes > 0) badges.push({ label: t("switcher.turnChanges", { count: entry.changes }, entry.changes), tone: "warning" })
      const isSplitTarget = props.pane === "split" && sessionId === ui.visibleSplitSessionId
      return {
        key: `turn-search:${entry.key}`,
        icon: entry.chapter ? BookOpen : Hash,
        label: `#${entry.sequence}`,
        ...(entry.preview === "" ? {} : { snippet: entry.preview }),
        ...(badges.length > 0 ? { badges } : {}),
        ...(isSplitTarget
          ? { run: () => ui.requestTranscriptJump(sessionId, { sequence: entry.sequence }) }
          : { to: { name: "chat-session", params: { sessionId }, query: { message: String(entry.sequence) } } }),
      }
    })
})
const sessionsByRecency = computed(() => sessions.workspaces
  .flatMap((workspace) => workspace.sessions.map((session) => ({ session, workspace: workspace.name })))
  .sort((left, right) => right.session.updatedAt - left.session.updatedAt))
const attentionSessions = computed(() => sessionsByRecency.value.filter(({ session }) => {
  const state = stateOf(session)
  return state === "waiting" || state === "failed" || state === "unread"
}))
const sessionsById = computed(() => new Map(sessionsByRecency.value.map((item) => [item.session.sessionId, item])))
const categories = computed<{ value: Category; label: string; count?: number }[]>(() => [
  { value: "all", label: t("switcher.all") },
  ...(attentionSessions.value.length > 0 ? [{ value: "attention" as const, label: t("switcher.attention"), count: attentionSessions.value.length }] : []),
  { value: "sessions", label: t("switcher.sessions") },
  ...(bodySearch.value ? [{ value: "messages" as const, label: t("switcher.messages") }] : []),
  { value: "workspaces", label: t("switcher.workspaces") },
  ...(scheduleSearch.value ? [{ value: "schedules" as const, label: t("schedules.title") }] : []),
  { value: "actions", label: t("switcher.actions") },
])

function matched(...fields: (string | undefined)[]): boolean {
  if (queryText.value === "") return true
  const text = fields.filter((field): field is string => field !== undefined && field !== "").join(" ")
  return fuzzyMatch(queryText.value, text) !== null
}

function labelSegments(label: string): SnippetSegment[] {
  const q = filePrefixed.value ? filePrefixText.value : turnPrefixed.value ? turnPrefixText.value : queryText.value
  if (q === "") return [{ text: label, hit: false }]
  const hit = fuzzyMatch(q, label)
  return hit === null ? [{ text: label, hit: false }] : fuzzySegments(label, hit.ranges)
}

type SnippetSegment = { text: string; hit: boolean }

/** Splits a message snippet into plain runs and the query words it matched, without rendering HTML. */
function snippetSegments(snippet: string, terms: readonly string[]): SnippetSegment[] {
  const escaped = [...new Set(terms.filter((term) => term !== ""))]
    .sort((left, right) => right.length - left.length)
    .map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
  if (escaped.length === 0) return snippet === "" ? [] : [{ text: snippet, hit: false }]
  const pattern = new RegExp(`(${escaped.join("|")})`, "gi")
  const segments: SnippetSegment[] = []
  let last = 0
  for (const match of snippet.matchAll(pattern)) {
    const index = match.index ?? 0
    if (index > last) segments.push({ text: snippet.slice(last, index), hit: false })
    segments.push({ text: match[0], hit: true })
    last = index + match[0].length
  }
  if (last < snippet.length) segments.push({ text: snippet.slice(last), hit: false })
  return segments.length === 0 ? [{ text: snippet, hit: false }] : segments
}

/**
 * The actions that match: those whose label begins with the words first, then those a name of theirs
 * holds, then those only their keywords hint at; each in its own order.
 */
function matchedActions(actions: readonly PaletteAction[]): PaletteAction[] {
  const q = queryText.value
  if (q === "") return [...actions]
  const scored: Array<{ action: PaletteAction; index: number; tier: number; score: number }> = []
  actions.forEach((action, index) => {
    const labelHit = fuzzyMatch(q, action.label)
    if (labelHit !== null) {
      scored.push({ action, index, tier: 0, score: labelHit.score })
      return
    }
    const aliasHit = fuzzyMatch(q, `${action.label} ${action.meta ?? ""} ${action.aliases}`)
    if (aliasHit !== null) {
      scored.push({ action, index, tier: 1, score: aliasHit.score })
      return
    }
    if (action.keywords !== undefined) {
      const kwHit = fuzzyMatch(q, action.keywords)
      if (kwHit !== null) scored.push({ action, index, tier: 2, score: kwHit.score })
    }
  })
  return scored
    .sort((left, right) => left.tier - right.tier || right.score - left.score || left.index - right.index)
    .map(({ action }) => action)
}

/** A new Session in the current Session's folder, or the folder the new-Session page is in. */
const newSessionRoute = computed<RouteLocationRaw>(() => {
  const cwd = current.value === undefined ? route.query.cwd : sessions.byId.get(current.value)?.cwd
  return { name: "chat-new", query: typeof cwd === "string" ? { cwd } : undefined }
})

function sessionRow({ session, workspace }: { session: SessionSummary; workspace: string }, hit?: SessionSearchHit): Row {
  const branch = git.places[session.cwd]?.branch
  const view = chat.views[session.sessionId]
  const pressure = sessionContextPressure(view)
  const cost = sessionEstimatedCost(view, (model) => models.priceOf(model))
  const costLabel = cost !== undefined && cost >= 0.10 ? formatUsd(cost, locale.value) : undefined
  const badges: NonNullable<Row["badges"]> = [
    ...(pressure === undefined ? [] : [{ label: `${pressure.percent}%`, tone: pressure.tone, mono: true, title: `${formatTokens(pressure.used)} / ${formatTokens(pressure.limit)} (${pressure.percent}%)` }]),
    ...(costLabel === undefined ? [] : [{ label: costLabel, mono: true, title: `${t("usage.estimatedCost")}: ${costLabel}` }]),
  ]
  return {
    key: hit === undefined ? session.sessionId : `message:${session.sessionId}:${hit.sequence}`,
    icon: hit === undefined ? CodeXml : MessageSquare,
    label: shown.value(sessionName(session)),
    secondary: workspace,
    snippet: hit === undefined ? undefined : shown.value(hit.snippet),
    sessionId: session.sessionId,
    state: stateOf(session),
    ...(branch === undefined ? {} : { branch }),
    ...(badges.length === 0 ? {} : { badges }),
    time: formatRelativeTimeShort(new Date(session.updatedAt), nowMs.value),
    to: { name: "chat-session", params: { sessionId: session.sessionId }, query: hit && { message: String(hit.sequence) } },
  }
}

function openSessionFile(entry: SessionFileEntry): void {
  const ensureRouted = (): void => {
    if (entry.sessionId !== routeSessionId.value) {
      void router.push({ name: "chat-session", params: { sessionId: entry.sessionId } })
    }
  }
  if (entry.open) {
    ensureRouted()
    filesStore.activate(entry.sessionId, entry.path)
    panes.show(entry.sessionId, "files")
    return
  }
  void filesStore.open(entry.sessionId, entry.path, undefined, true).then((opened) => {
    if (opened) ensureRouted()
    else toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: entry.relative })
  }, (cause: unknown) => {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  })
}

function sessionFileRow(entry: SessionFileEntry): Row {
  const marks = [entry.open ? t("composer.mentionOpen") : "", entry.changed ? t("composer.mentionChanged") : ""].filter(Boolean).join(" · ")
  return {
    key: `session-file:${entry.sessionId}:${entry.path}`,
    icon: FileText,
    label: entry.relative,
    ...(marks === "" ? {} : { meta: marks }),
    fileEntry: true,
    run: () => openSessionFile(entry),
    altRun: () => ui.requestComposerInsert(entry.sessionId, fileLink(`@${entry.relative}`, entry.path)),
  }
}

const groups = computed(() => {
  if (!ui.switcherOpen) return []
  const result: { id: string; label: string; rows: Row[] }[] = []
  const add = (id: string, label: string, rows: Row[]): void => {
    if (rows.length) result.push({ id, label, rows })
  }
  if (filePrefixed.value) {
    add("sessionFiles", t("switcher.files"), fileSearchEntries.value.slice(0, LIMIT).map(sessionFileRow))
    return result
  }
  if (turnPrefixed.value) {
    add("turns", t("switcher.turns"), turnRows.value)
    return result
  }
  const showRecent = recentCommandRows.value.length > 0 && (actionMode.value || queryText.value === "")
  const recentKeys = new Set(showRecent ? recentCommandRows.value.map((row) => row.key) : [])
  if (showRecent) add("recentCommands", t("switcher.recentCommands"), recentCommandRows.value)
  const all = scope.value === "all"
  if (scope.value === "attention") {
    add("attention", t("switcher.attention"), attentionSessions.value
      .filter(({ session, workspace }) => matched(session.title, session.preview, workspace, session.cwd))
      .slice(0, LIMIT)
      .map((item) => sessionRow(item)))
  }
  if (all && route.name === "chat-session" && current.value !== undefined) {
    const files = sessionFiles.value
      .filter((entry) => queryText.value === "" || matched(entry.relative, entry.path))
      .slice(0, 6)
    add("sessionFiles", t("switcher.sessionFiles"), files.map(sessionFileRow))
  }
  if (all || scope.value === "sessions") {
    const recent = all && queryText.value === ""
    add("sessions", t(recent ? "switcher.recent" : "switcher.sessions"), sessionsByRecency.value
      .filter(({ session, workspace }) => matched(session.title, session.preview, workspace, session.cwd))
      .slice(0, recent ? RECENT_LIMIT : LIMIT)
      .map((item) => sessionRow(item)))
  }
  if (all && queryText.value !== "") {
    // Ahead of the results that arrive later, so the rows above them stay put; the last starts a
    // Session with the words, as Claude Code's palette does.
    const text = queryText.value
    add("actions", t("switcher.actions"), [
      ...matchedActions(actionGroups.value.flatMap((group) => group.rows)).slice(0, ACTION_LIMIT),
      {
        key: "action:new-with",
        icon: MessageSquarePlus,
        label: t("switcher.newWith", { text }),
        run: () => {
          ui.requestNewSessionText(text)
          void router.push(newSessionRoute.value)
        },
      },
    ])
  }
  if (searchesMessages.value) {
    // In "All", one row per Session: hits come best first, so its first hit is the one it opens at.
    // The Messages scope keeps every hit, so a Session can list each message that matched.
    let hits: SessionSearchHit[]
    if (scope.value === "messages") hits = matches.value.slice(0, LIMIT)
    else {
      const best = new Map<string, SessionSearchHit>()
      for (const hit of matches.value) if (!best.has(hit.sessionId)) best.set(hit.sessionId, hit)
      hits = [...best.values()]
    }
    add("messages", t("switcher.messages"), hits.flatMap((hit) => {
      const known = sessionsById.value.get(hit.sessionId)
      return known === undefined ? [] : [sessionRow(known, hit)]
    }))
  }
  if (scope.value === "workspaces" || all && queryText.value !== "") {
    add("workspaces", t("switcher.workspaces"), sessions.workspaces
      .filter((workspace) => matched(workspace.name, workspace.cwd))
      .slice(0, LIMIT)
      .map((workspace) => ({
        key: `workspace:${workspace.cwd}`,
        icon: Folder,
        label: workspace.name,
        secondary: workspace.cwd,
        to: { name: "chat-new", query: { cwd: workspace.cwd } },
      })))
  }
  if (searchesSchedules.value) {
    add("schedules", t("schedules.title"), jobs.value.filter((job) => matched(job.name, job.cwd)).slice(0, LIMIT)
      .map((job) => ({
        key: `schedule:${job.id}`,
        icon: CalendarClock,
        label: job.name,
        secondary: job.enabled ? undefined : t("schedules.paused"),
        to: { name: "schedules", query: { job: job.id } },
      })))
  }
  if (scope.value === "actions") for (const group of actionGroups.value) add(group.id, group.label, matchedActions(group.rows).filter((row) => !recentKeys.has(row.key)))
  if (all && queryText.value === "") {
    add("actions", t("switcher.actions"), [{
      key: "action:new",
      icon: MessageSquarePlus,
      label: t("sidebar.newSession"),
      to: newSessionRoute.value,
    }])
  }
  return result
})
const rows = computed(() => groups.value.flatMap((group) => group.rows))
const picked = computed(() => rows.value.find((row) => row.key === activeKey.value)
  ?? (queryText.value === "" ? rows.value.find((row) => row.key !== current.value && row.fileEntry !== true) : undefined)
  ?? rows.value[0])
const pickedIndex = computed(() => picked.value === undefined ? -1 : rows.value.indexOf(picked.value))
const rowId = (row: Row) => `${id}-${encodeURIComponent(row.key)}`
const switcherBusy = computed(() => searching.value || loadingJobs.value || fileSearching.value)
const switcherFailed = computed(() => searchError.value || jobsError.value || fileSearchError.value)
watch(query, () => { activeKey.value = undefined })
watch(() => attentionSessions.value.length, (count) => {
  if (count === 0 && category.value === "attention") category.value = "all"
})

watch([queryText, () => ui.switcherOpen, searchesMessages, () => connection.phase, prefixed], ([value, open, available, phase, isPrefixed], _, onCleanup) => {
  matches.value = []
  searchError.value = false
  searching.value = false
  if (!open || !available || phase !== "connected" || value === "" || isPrefixed) return
  searching.value = true
  let stale = false
  const timer = setTimeout(async () => {
    if (inFlight !== undefined) await inFlight.catch(() => undefined)
    if (stale) return
    const pending = connection.client.call("session.search", { query: value }, readSessionSearch, 60_000)
    inFlight = pending
    try {
      const result = await pending
      if (!stale) matches.value = result
    } catch {
      if (!stale) searchError.value = true
    } finally {
      if (inFlight === pending) inFlight = undefined
      if (!stale) searching.value = false
    }
  }, 240)
  onCleanup(() => { stale = true; clearTimeout(timer) })
})

const canSearchSessionFiles = computed(() => current.value !== undefined && chat.views[current.value]?.methods.includes("session.files.search") === true)
watch([filePrefixText, filePrefixed, current, canSearchSessionFiles, () => ui.switcherOpen, () => connection.phase], ([value, active, sessionId, supported, open, phase], _, onCleanup) => {
  searchedFiles.value = []
  fileSearching.value = false
  fileSearchError.value = false
  if (!open || !active || sessionId === undefined || !supported || phase !== "connected") return
  fileSearching.value = true
  let stale = false
  const timer = setTimeout(async () => {
    if (stale) return
    try {
      const result = await chat.searchFiles(sessionId, value)
      if (!stale) {
        searchedFiles.value = result
        fileSearchError.value = false
      }
    } catch {
      if (!stale) fileSearchError.value = true
    } finally {
      if (!stale) fileSearching.value = false
    }
  }, 220)
  onCleanup(() => { stale = true; clearTimeout(timer) })
})

watch([turnPrefixed, current, () => ui.switcherOpen, () => connection.phase], async ([active, sessionId, open, phase], _, onCleanup) => {
  if (!open) {
    sessionPrompts.value = undefined
    return
  }
  if (!active || sessionId === undefined || phase !== "connected" || !connection.supports("session.prompts")) return
  if (sessionPrompts.value?.sessionId === sessionId) return
  let stale = false
  onCleanup(() => { stale = true })
  try {
    const read = await chat.prompts(sessionId)
    if (!stale) sessionPrompts.value = { sessionId, prompts: read.prompts, chapters: read.chapters }
  } catch {
    // Fall back to loaded rows only.
  }
})

watch([() => ui.switcherOpen, searchesSchedules, () => connection.phase], async ([open, available, phase], _, onCleanup) => {
  jobs.value = []
  jobsError.value = false
  loadingJobs.value = false
  if (!open || !available || phase !== "connected") return
  let stale = false
  onCleanup(() => { stale = true })
  loadingJobs.value = true
  try {
    const result = await connection.client.call("schedule.list", {}, readScheduleJobs)
    if (!stale) jobs.value = result
  } catch {
    if (!stale) jobsError.value = true
  } finally {
    if (!stale) loadingJobs.value = false
  }
})

watch(() => ui.switcherOpen, async (open) => {
  await nextTick()
  const element = dialog.value
  if (element === undefined || ui.switcherOpen !== open || !element.isConnected) return
  if (open && !element.open) {
    if (models.available && models.providers === undefined) void models.load()
    query.value = ""
    category.value = "all"
    activeKey.value = undefined
    ime.composing.value = false
    element.showModal()
    field.value?.focus()
  } else if (!open && element.open) element.close()
}, { immediate: true })

function selectCategory(value: Category): void {
  // Another category than a prefixed search (`>`, `@`, `#`) keeps the words typed after the prefix.
  if (actionMode.value && value !== "actions") query.value = queryText.value
  else if (filePrefixed.value) query.value = filePrefixText.value
  else if (turnPrefixed.value) query.value = turnPrefixText.value
  category.value = value
  activeKey.value = undefined
  field.value?.focus()
}

function applyPrefix(prefix: ">" | "@" | "#"): void {
  query.value = prefix
  activeKey.value = undefined
  void nextTick(() => {
    field.value?.focus()
    const end = field.value?.value.length
    if (end !== undefined) field.value?.setSelectionRange?.(end, end)
  })
}

function clearPrefix(): void {
  if (actionMode.value) query.value = queryText.value
  else if (filePrefixed.value) query.value = filePrefixText.value
  else if (turnPrefixed.value) query.value = turnPrefixText.value
  activeKey.value = undefined
  field.value?.focus()
}

function cycleCategory(step: 1 | -1): void {
  if (prefixed.value) {
    selectCategory(step > 0 ? "all" : (categories.value.at(-1)?.value ?? "all"))
    return
  }
  const index = categories.value.findIndex(({ value }) => value === scope.value)
  const next = (index + step + categories.value.length) % categories.value.length
  const selected = categories.value[next]
  if (selected !== undefined) selectCategory(selected.value)
}

function jumpRow(index: number): void {
  const row = rows.value[index]
  if (row === undefined) return
  activeKey.value = row.key
  void nextTick(() => {
    document.getElementById(rowId(row))?.scrollIntoView({ block: "nearest" })
  })
}

function move(step: 1 | -1): void {
  const selected = picked.value
  if (selected === undefined) return
  const next = (rows.value.indexOf(selected) + step + rows.value.length) % rows.value.length
  activeKey.value = rows.value[next]?.key
  void nextTick(() => {
    if (picked.value) document.getElementById(rowId(picked.value))?.scrollIntoView({ block: "nearest" })
  })
}

/**
 * Opens a row's page or runs its action, once the dialog has closed and given the focus back, so a
 * menu or field the action opens takes it. An action runs within the key press or click, as a file
 * chooser and the clipboard need.
 */
function go(row: Row): void {
  dialog.value?.close()
  if (!row.keepsDrawer) ui.drawerOpen = false
  if (row.run !== undefined) {
    if (/^(?:shell|efficiency|command|preference|page|desktop):/.test(row.key)) rememberCommand(row.key)
    row.run()
  }
  else if (row.to !== undefined) void router.push(row.to)
}

function rememberCommand(key: string): void {
  const next = [key, ...recentCommandKeys.value.filter((item) => item !== key)].slice(0, RECENT_COMMANDS_LIMIT)
  recentCommandKeys.value = next
  try { localStorage.setItem(RECENT_COMMANDS_KEY, JSON.stringify(next)) } catch { /* best effort */ }
}

function rowPinned(row: Row): boolean {
  return row.sessionId !== undefined && ui.pinnedSessions.includes(row.sessionId)
}

function rowUnread(row: Row): boolean {
  return row.sessionId !== undefined && ui.unread.includes(row.sessionId)
}

function togglePinRow(row: Row): void {
  if (row.sessionId !== undefined) ui.togglePinSession(row.sessionId)
}

function markRowRead(row: Row): void {
  if (row.sessionId !== undefined) ui.markRead(row.sessionId)
}

function goAlt(row: Row): void {
  if (row.altRun === undefined) return
  dialog.value?.close()
  if (!row.keepsDrawer) ui.drawerOpen = false
  row.altRun()
}

function canSplitRow(row: Row | undefined): boolean {
  return row?.sessionId !== undefined
    && ui.splitAvailable
    && route.name === "chat-session"
    && row.sessionId !== routeSessionId.value
    && row.sessionId !== ui.visibleSplitSessionId
}

/** Opens a Session beside the routed one in split view, where the shell has room and a chat is routed. */
function openSplit(row: Row): void {
  if (!canSplitRow(row)) return
  const sessionId = row.sessionId!
  dialog.value?.close()
  if (!row.keepsDrawer) ui.drawerOpen = false
  ui.openSplit(sessionId)
}

/** Opens a Session in a desktop window of its own. */
function openWindow(row: Row): void {
  const sessionId = row.sessionId
  if (sessionId === undefined || !desktop) return
  dialog.value?.close()
  if (!row.keepsDrawer) ui.drawerOpen = false
  void openSessionWindow(sessionId).catch((cause: unknown) => {
    toast.push({ tone: "danger", title: t("sidebar.actionFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  })
}

function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  if (event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) {
    const key = event.key.toLowerCase()
    if (key === "n" || key === "p") {
      event.preventDefault()
      move(key === "n" ? 1 : -1)
      field.value?.focus()
    }
    return
  }
  if (event.ctrlKey || event.metaKey) return
  const target = picked.value
  const onNativeButton = event.target instanceof HTMLButtonElement
  if (event.key === "Enter" && event.altKey && !event.shiftKey) {
    if (target?.altRun !== undefined) {
      event.preventDefault()
      goAlt(target)
    } else if (canSplitRow(target)) {
      event.preventDefault()
      openSplit(target!)
    }
    return
  }
  if (event.key === "Enter" && event.shiftKey && !event.altKey) {
    if (desktop && target?.sessionId !== undefined) {
      event.preventDefault()
      openWindow(target)
    }
    return
  }
  if (event.altKey) return
  if (event.key === "Escape") {
    if (ime.recentlyComposing()) {
      event.stopPropagation()
      return
    }
    event.preventDefault()
    dialog.value?.close()
  } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault()
    move(event.key === "ArrowDown" ? 1 : -1)
    if (onNativeButton) field.value?.focus()
  } else if ((event.key === "Home" || event.key === "End") && (query.value === "" || onNativeButton) && rows.value.length > 0) {
    event.preventDefault()
    jumpRow(event.key === "Home" ? 0 : rows.value.length - 1)
    if (onNativeButton) field.value?.focus()
  } else if (event.key === "Tab") {
    event.preventDefault()
    cycleCategory(event.shiftKey ? -1 : 1)
  } else if ((event.key === "ArrowLeft" || event.key === "ArrowRight") && (query.value === "" || onNativeButton) && !event.shiftKey) {
    event.preventDefault()
    cycleCategory(event.key === "ArrowRight" ? 1 : -1)
  } else if (event.key === "Enter" && !onNativeButton && picked.value !== undefined) {
    event.preventDefault()
    go(picked.value)
  }
}

function onClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) element.close()
}

function onCancel(event: Event): void {
  ime.cancel(event, () => dialog.value?.close())
}
const stopStoredCommands = onStoredElsewhere(RECENT_COMMANDS_KEY, () => { recentCommandKeys.value = readRecentCommands() })
onBeforeUnmount(() => {
  stopStoredCommands()
  if (dialog.value?.open === true) dialog.value.close()
})
</script>

<template>
  <dialog ref="dialog" class="ui-dialog palette session-switcher" :aria-label="t('switcher.title')" @cancel="onCancel" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @close="ui.switcherOpen = false" @click="onClick" @keydown="onKeydown">
    <header class="switcher-header">
      <div class="switcher-field">
        <span v-if="activePrefix" class="switcher-prefix-pill">
          <kbd class="ui-kbd">{{ activePrefix }}</kbd>
          <span>{{ activePrefixLabel }}</span>
          <button type="button" class="switcher-prefix-clear" :aria-label="t('switcher.clearPrefix')" v-tooltip="t('switcher.clearPrefix')" @mousedown.prevent @click="clearPrefix"><X :size="11" aria-hidden="true" /></button>
        </span>
        <input
          ref="field"
          v-model="query"
          class="ui-field"
          type="search"
          maxlength="128"
          role="combobox"
          aria-autocomplete="list"
          aria-expanded="true"
          :aria-controls="id"
          :aria-activedescendant="picked ? rowId(picked) : undefined"
          :placeholder="t('switcher.placeholder')"
          :aria-label="t('switcher.title')"
        >
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="dialog?.close()"><X aria-hidden="true" /></button>
      </div>
      <div v-if="query === '' && canPrefixedSearch" class="switcher-prefixes" role="group" :aria-label="t('switcher.prefixes')">
        <button type="button" class="ui-chip" @mousedown.prevent @click="applyPrefix('>')"><kbd class="ui-kbd">&gt;</kbd>{{ t("switcher.prefixCommands") }}</button>
        <button type="button" class="ui-chip" @mousedown.prevent @click="applyPrefix('@')"><kbd class="ui-kbd">@</kbd>{{ t("switcher.prefixFiles") }}</button>
        <button type="button" class="ui-chip" @mousedown.prevent @click="applyPrefix('#')"><kbd class="ui-kbd">#</kbd>{{ t("switcher.prefixTurns") }}</button>
      </div>
      <div class="switcher-categories" role="group" :aria-label="t('switcher.categories')">
        <button v-for="item in categories" :key="item.value" type="button" class="ui-button" data-variant="ghost" data-size="sm" :aria-pressed="!prefixed && scope === item.value" @click="selectCategory(item.value)">
          {{ item.label }}<span v-if="item.count !== undefined" class="ui-badge switcher-category-count" data-size="sm" :data-tone="!prefixed && scope === item.value ? 'primary' : undefined">{{ item.count }}</span>
        </button>
      </div>
    </header>
    <div :id="id" class="switcher-list" role="listbox" :aria-label="t('switcher.title')">
      <div v-for="group in groups" :key="group.id" class="switcher-group" role="group" :aria-label="group.label">
        <p class="ui-menu-label" aria-hidden="true">{{ group.label }}</p>
        <div
          v-for="row in group.rows"
          :key="row.key"
          class="switcher-row"
          role="presentation"
          :data-highlighted="row === picked ? '' : undefined"
          @pointermove="activeKey = row.key"
        >
          <button
            :id="rowId(row)"
            type="button"
            role="option"
            class="ui-menu-item switcher-row-main"
            :class="{ 'message-match': row.snippet !== undefined }"
            tabindex="-1"
            :aria-selected="row === picked"
            :data-highlighted="row === picked ? '' : undefined"
            @click="go(row)"
          >
            <span class="switcher-icon">
              <LoaderCircle v-if="row.state === 'running'" class="is-spinning" aria-hidden="true" />
              <component :is="row.icon" v-else aria-hidden="true" />
              <span v-if="row.state === 'waiting' || row.state === 'unread' || row.state === 'failed'" class="status-dot" :data-state="row.state" :title="t(`sidebar.state.${row.state}`)" />
            </span>
            <span class="switcher-label">
              <span class="switcher-title"><template v-for="(part, index) in labelSegments(row.label)" :key="index"><mark v-if="part.hit" class="switcher-hit">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template><small v-if="row.secondary" class="switcher-secondary"> · {{ row.secondary }}</small></span>
              <small v-if="row.snippet !== undefined" class="switcher-snippet">
                <template v-for="(part, index) in snippetSegments(row.snippet, highlightTerms)" :key="index">
                  <mark v-if="part.hit" class="switcher-hit">{{ part.text }}</mark>
                  <template v-else>{{ part.text }}</template>
                </template>
              </small>
            </span>
            <span v-if="row.branch !== undefined || row.time !== undefined" class="switcher-session-meta">
              <span v-if="row.branch !== undefined" class="switcher-branch" :title="row.branch">{{ row.branch }}</span>
              <span v-if="row.time !== undefined" class="switcher-time">{{ row.time }}</span>
            </span>
            <span v-if="row.badges !== undefined" class="switcher-badges">
              <span v-for="(badge, index) in row.badges" :key="index" class="ui-badge" data-size="sm" :data-tone="badge.tone" :data-mono="badge.mono || undefined" :title="badge.title">{{ badge.label }}</span>
            </span>
            <span v-if="row.meta !== undefined" :class="row.meta.startsWith('/') ? 'ui-menu-meta' : 'switcher-state'">{{ row.meta }}</span>
            <kbd v-if="row.keys !== undefined" class="ui-menu-meta switcher-keycap">{{ row.keys }}</kbd>
            <span v-if="row.current" class="switcher-current"><Check aria-hidden="true" /><span class="sr-only">{{ t("switcher.current") }}</span></span>
            <CornerDownLeft v-if="row === picked" class="switcher-enter" aria-hidden="true" />
          </button>
          <button
            v-if="row.sessionId !== undefined"
            type="button"
            class="ui-icon-button switcher-quick"
            data-variant="ghost"
            data-size="xs"
            tabindex="-1"
            :aria-label="rowPinned(row) ? t('sidebar.unpin') : t('sidebar.pin')"
            v-tooltip="rowPinned(row) ? t('sidebar.unpin') : t('sidebar.pin')"
            @mousedown.prevent
            @click.stop="togglePinRow(row)"
          >
            <PinOff v-if="rowPinned(row)" aria-hidden="true" /><Pin v-else aria-hidden="true" />
          </button>
          <button
            v-if="rowUnread(row)"
            type="button"
            class="ui-icon-button switcher-quick"
            data-variant="ghost"
            data-size="xs"
            tabindex="-1"
            :aria-label="t('sidebar.markRead')"
            v-tooltip="t('sidebar.markRead')"
            @mousedown.prevent
            @click.stop="markRowRead(row)"
          >
            <CheckCheck aria-hidden="true" />
          </button>
          <button
            v-if="canSplitRow(row)"
            type="button"
            class="ui-icon-button switcher-split"
            data-variant="ghost"
            data-size="xs"
            tabindex="-1"
            :aria-label="t('switcher.openInSplit')"
            v-tooltip="{ text: t('switcher.openInSplit'), keys: `${altKey}↵` }"
            @mousedown.prevent
            @click.stop="openSplit(row)"
          >
            <Columns2 aria-hidden="true" />
          </button>
        </div>
      </div>
      <p v-if="switcherBusy" class="menu-empty" role="status">{{ t("switcher.searching") }}</p>
      <p v-else-if="switcherFailed" class="menu-empty" role="status">{{ t("switcher.searchFailed") }}</p>
      <p v-else-if="rows.length === 0" class="menu-empty" role="status">{{ t(scope === "messages" && queryText === "" ? "switcher.messagePrompt" : "switcher.none") }}</p>
    </div>
    <footer class="switcher-keys" aria-hidden="true">
      <span>{{ t("common.close") }} <kbd class="ui-kbd">Esc</kbd></span>
      <span>{{ t("switcher.switchCategory") }} <kbd class="ui-kbd">Tab</kbd><kbd class="ui-kbd">{{ shiftKey }}Tab</kbd><template v-if="query === ''"><kbd class="ui-kbd">←</kbd><kbd class="ui-kbd">→</kbd></template></span>
      <span v-if="query === ''">{{ t("switcher.actionsOnly") }} <kbd class="ui-kbd">&gt;</kbd></span>
      <span v-if="query === '' && canPrefixedSearch">{{ t("switcher.filesPrefix") }} <kbd class="ui-kbd">@</kbd></span>
      <span v-if="query === '' && canPrefixedSearch">{{ t("switcher.turnsPrefix") }} <kbd class="ui-kbd">#</kbd></span>
      <span>{{ t("switcher.move") }} <kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd></span>
      <span>{{ t(picked?.run !== undefined && picked.fileEntry !== true ? "switcher.run" : "switcher.open") }} <kbd class="ui-kbd">↵</kbd></span>
      <span v-if="picked?.altRun !== undefined">{{ t("switcher.reference") }} <kbd class="ui-kbd">{{ mac ? "⌥" : "Alt" }}</kbd><kbd class="ui-kbd">↵</kbd></span>
      <span v-if="canSplitRow(picked)">{{ t("switcher.split") }} <kbd class="ui-kbd">{{ mac ? "⌥" : "Alt" }}</kbd><kbd class="ui-kbd">↵</kbd></span>
      <span v-if="desktop && picked?.sessionId !== undefined">{{ t("switcher.window") }} <kbd class="ui-kbd">{{ mac ? "⇧" : "Shift" }}</kbd><kbd class="ui-kbd">↵</kbd></span>
      <span v-if="rows.length > 0 && pickedIndex >= 0" class="switcher-count">{{ pickedIndex + 1 }} / {{ rows.length }}</span>
    </footer>
  </dialog>
</template>

<style scoped>
/* The column and height hold while it fades out, too, as an action closes it; only `display` waits for [open]. */
.session-switcher { width: min(672px, calc(100vw - var(--space-8))); height: min(576px, 84dvh); flex-direction: column; margin: auto; padding: 0; border-radius: var(--radius-2xl); }
.session-switcher[open] { display: flex; }
.session-switcher::backdrop { background: rgb(2 7 19 / 38%); }
.switcher-header { padding: var(--space-3) var(--space-5); border-bottom: 1px solid var(--border); }
.switcher-field { display: flex; align-items: center; gap: var(--space-2); }
.switcher-prefix-pill { display: inline-flex; flex: none; align-items: center; gap: 4px; height: 24px; padding: 0 5px 0 7px; border-radius: var(--radius-pill); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.switcher-prefix-pill .ui-kbd { min-width: 0; height: auto; padding: 0; border: 0; background: transparent; color: inherit; }
.switcher-prefix-clear { display: inline-flex; align-items: center; justify-content: center; width: 16px; height: 16px; padding: 0; border: 0; border-radius: 50%; background: transparent; color: inherit; opacity: 0.72; cursor: pointer; }
.switcher-prefix-clear:hover { background: color-mix(in oklab, var(--primary) 18%, transparent); opacity: 1; }
.switcher-field .ui-field { min-width: 0; height: 36px; flex: 1; padding-inline: var(--space-1); border-color: transparent; background: transparent; font-size: var(--text-base); box-shadow: none; }
.switcher-field .ui-field:focus-visible { border-color: var(--border); }
.switcher-field input::-webkit-search-cancel-button { display: none; }
.switcher-categories { display: flex; flex-wrap: wrap; gap: var(--space-1); margin-top: var(--space-1); }
.switcher-prefixes { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-top: var(--space-2); }
.switcher-prefixes .ui-chip { height: 22px; gap: 4px; padding: 0 6px; font-size: var(--text-xs); }
.switcher-prefixes .ui-kbd { min-width: 0; height: auto; padding: 0; border: 0; background: transparent; }
.switcher-categories .ui-button { padding-inline: var(--space-3); font-weight: var(--weight-ui); }
.switcher-categories .ui-button[aria-pressed="true"] { background: var(--press); }
.switcher-list { min-height: 0; flex: 1; overflow-y: auto; padding: var(--space-3) var(--space-2); }
.switcher-group + .switcher-group { margin-top: var(--space-2); }
.switcher-group .ui-menu-label { padding-inline: var(--space-3); }
.switcher-row { display: flex; min-width: 0; align-items: center; }
.switcher-row > .ui-menu-item { min-width: 0; flex: 1; }
.switcher-list .ui-menu-item { min-height: 36px; padding-inline: var(--space-3); color: var(--muted-foreground); font-size: var(--text-base); font-weight: var(--weight-ui); }
.switcher-list .ui-menu-item[data-highlighted] { background: var(--press); color: var(--foreground); }
.switcher-icon { position: relative; display: grid; width: 18px; height: 18px; flex: none; place-items: center; }
.switcher-icon svg { width: 16px; height: 16px; }
.switcher-icon .status-dot { position: absolute; top: 0; right: -2px; }
.switcher-label { display: grid; min-width: 0; flex: 1; }
.switcher-title, .switcher-snippet { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.switcher-secondary, .switcher-snippet { color: var(--muted-foreground); font-size: var(--text-sm); }
.switcher-hit { padding: 0; border-radius: 2px; background: color-mix(in oklab, var(--primary) 24%, transparent); color: var(--foreground); }
.switcher-list .message-match { height: auto; min-height: var(--space-12); padding-block: var(--space-2); }
.switcher-state { flex: none; color: var(--muted-foreground); font-size: var(--text-sm); }
.switcher-badges { display: inline-flex; flex: none; align-items: center; gap: 4px; }
.switcher-badges .ui-badge { height: 18px; font-size: var(--text-2xs); }
.switcher-session-meta { display: inline-flex; min-width: 0; flex: none; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); }
.switcher-branch { max-width: 120px; overflow: hidden; font-family: var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.switcher-time { flex: none; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.switcher-split, .switcher-quick { flex: none; opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.switcher-split { margin-right: 2px; }
.switcher-quick { margin-right: 1px; }
.switcher-row:is(:hover, [data-highlighted]) :is(.switcher-split, .switcher-quick), .switcher-row:focus-within :is(.switcher-split, .switcher-quick) { opacity: 1; pointer-events: auto; }
.switcher-keycap { padding: 1px 5px; border: 1px solid var(--border); border-radius: var(--control-xs-radius); }
/* relative: its hidden label would otherwise sit far down the list and make the dialog itself scroll. */
.switcher-current { position: relative; display: grid; flex: none; place-items: center; color: var(--foreground); }
.switcher-current svg { width: 16px; height: 16px; }
.switcher-list .ui-menu-item .switcher-enter { flex: none; }
.switcher-keys { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2) var(--space-4); padding: var(--space-3) var(--space-5); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-xs); }
.switcher-keys .ui-kbd { margin-left: var(--space-1); }
.switcher-count { margin-left: auto; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.switcher-category-count { margin-left: var(--space-1); }

@media (max-width: 520px) {
  .switcher-header, .switcher-keys { padding-inline: var(--space-3); }
}
@media (hover: none) {
  .switcher-split, .switcher-quick { opacity: 1; pointer-events: auto; }
}
</style>
