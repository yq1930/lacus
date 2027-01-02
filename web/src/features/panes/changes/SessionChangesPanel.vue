<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, Copy, FileCode, Keyboard, MessageSquare, Minus, Plus, RefreshCw, Search, Sparkles, Trash2, X } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { fileLink } from "../../../mentions"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useUiStore, type ReviewNote } from "../../../stores/ui"
import DiffLines from "../../../components/DiffLines.vue"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
import { parseGitDiff, type GitChangedFile, type GitChanges, type GitDiff } from "../../../rpc/git"
import { fencedBlock } from "../../session/composer/composer-commands"
import type { DiffLine } from "../../session/transcript/tool-display"
import FileContextMenu from "../files/FileContextMenu.vue"
import { fileLanguage } from "../files/file-language"
import { runStageBatched } from "../git/stage-batch"
import { sessionChanges, workspacePath, type FileEdit } from "./session-changes"
import { useDiffListKeyboard } from "./useDiffListKeyboard"

/**
 * The detail panel's review of what the Session's main line changed: every
 * file its `write` and `edit` calls touched, with each call's diff in order.
 * Picking a line opens a comment on it; the comments go into the main
 * composer together, as one message for the operator to send. A right click
 * on a file opens what else can be done with it. A file the model points at
 * (`show_pane`) opens, and the view scrolls to it.
 */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const mask = useSecretMask()
const chat = useChatStore()
const connection = useConnectionStore()
const filesStore = useFilesStore()
const git = useGitStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()

const view = computed(() => chat.views[props.sessionId])
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)
const files = computed(() => sessionChanges(view.value?.structuralRows ?? view.value?.rows ?? [], cwd.value))
const fileFilter = ref("")
const filterQuery = computed(() => fileFilter.value.trim().toLowerCase())
type QuickFilter = "all" | "added" | "modified" | "deleted" | "notes"
const quickFilter = ref<QuickFilter>("all")
function turnHasNotes(file: { edits: readonly FileEdit[] }): boolean {
  return file.edits.some((edit) => notes.value.some((note) => note.key.startsWith(`${edit.key}:`)))
}
function treeHasNotes(rowKey: string): boolean {
  return notes.value.some((note) => note.key.startsWith(`${rowKey}:`))
}
const visibleFiles = computed(() => {
  const query = filterQuery.value
  return files.value.filter((file) => {
    if (hideReviewed.value && isTurnReviewed(file.path)) return false
    if (quickFilter.value === "notes" && !turnHasNotes(file)) return false
    if (query === "") return true
    return workspacePath(file.path, cwd.value).toLowerCase().includes(query) || file.path.toLowerCase().includes(query)
  })
})
const running = computed(() => view.value?.sessionRunning === true || view.value?.running === true)
const totals = computed(() => files.value.reduce((sum, file) => ({ added: sum.added + file.added, removed: sum.removed + file.removed }), { added: 0, removed: 0 }))
/** Files the reader explicitly folded or unfolded; unset entries fall back to `defaultFoldedPaths`. */
const folded = ref<Record<string, boolean>>({})
const DEFAULT_EXPANDED_FILES = 3
const DEFAULT_EXPANDED_LINES = 250
const DEFAULT_SINGLE_FILE_MAX_LINES = 200
function fileLineCount(file: { edits: readonly FileEdit[] }): number {
  let total = 0
  for (const edit of file.edits) total += edit.lines.length
  return total
}
const defaultFoldedPaths = computed(() => {
  const set = new Set<string>()
  const list = files.value
  let openFiles = 0
  let openLines = 0
  for (const file of list) {
    const count = fileLineCount(file)
    const tooBigAlone = list.length > 1 && count > DEFAULT_SINGLE_FILE_MAX_LINES
    if (tooBigAlone || openFiles >= DEFAULT_EXPANDED_FILES || (openFiles > 0 && openLines + count > DEFAULT_EXPANDED_LINES)) {
      set.add(file.path)
    } else {
      openFiles++
      openLines += count
    }
  }
  return set
})
function isTurnFolded(path: string): boolean {
  const explicit = folded.value[path]
  return explicit !== undefined ? explicit : defaultFoldedPaths.value.has(path)
}
const allFolded = computed(() => visibleFiles.value.length > 0 && visibleFiles.value.every((file) => isTurnFolded(file.path)))
const notes = computed(() => ui.reviewNotes[props.sessionId] ?? [])
const mode = ref<"turn" | "tree">("turn")
const treeModeAvailable = computed(() => git.changesAvailable && cwd.value !== undefined && git.places[cwd.value]?.root !== undefined)
const tree = ref<GitChanges>()
const treeLoading = ref(false)
const treeError = ref("")
const treeCount = computed(() => tree.value === undefined ? 0 : tree.value.staged.length + tree.value.unstaged.length + tree.value.untracked.length)
type DiffState = { status: "loading" | "loaded" | "failed"; diff?: GitDiff; lines?: DiffLine[]; error?: string }
type TreeRow = { file: GitChangedFile; key: string; open: boolean; diff?: DiffState }
type TreeGroup = { key: "staged" | "unstaged" | "untracked"; title: string; staged: boolean; action: "stage" | "unstage"; files: TreeRow[] }
const expanded = ref<Record<string, boolean>>({})
const diffs = ref<Record<string, DiffState>>({})
const pending = ref<string>()
let treeGeneration = 0
let diffGeneration = 0
let copyAllSeq = 0
let treeDirectory: string | undefined
let loadedTreeRevision: number | undefined
let panelActive = true
let treeStale = false
let unmounted = false

function isAdded(status: string): boolean {
  return status === "A" || status === "?"
}

function normalizeDirectory(path: string): string {
  return path.replace(/\\/g, "/").replace(/\/+$/, "")
}
const treeGroups = computed<TreeGroup[]>(() => {
  const current = tree.value
  if (current === undefined) return []
  const build = (key: TreeGroup["key"], title: string, staged: boolean, action: "stage" | "unstage", list: GitChangedFile[]): TreeGroup => ({
    key, title, staged, action,
    files: list.map((file) => {
      const rowKey = diffKey(staged, file.path)
      const open = expanded.value[rowKey] === true
      return { file, key: rowKey, open, diff: open ? diffs.value[rowKey] ?? { status: "loading" } : undefined }
    }),
  })
  return [
    ...(current.staged.length > 0 ? [build("staged", t("git.staged"), true, "unstage", current.staged)] : []),
    ...(current.unstaged.length > 0 ? [build("unstaged", t("git.unstaged"), false, "stage", current.unstaged)] : []),
    ...(current.untracked.length > 0 ? [build("untracked", t("git.untracked"), false, "stage", current.untracked)] : []),
  ]
})
const visibleTreeGroups = computed<TreeGroup[]>(() => {
  const query = filterQuery.value
  return treeGroups.value
    .map((group) => ({
      ...group,
      files: group.files.filter((row) => {
        if (hideReviewed.value && isTreeReviewed(row.key)) return false
        if (quickFilter.value === "added" && !isAdded(row.file.status)) return false
        if (quickFilter.value === "modified" && (isAdded(row.file.status) || row.file.status === "D")) return false
        if (quickFilter.value === "deleted" && row.file.status !== "D") return false
        if (quickFilter.value === "notes" && !treeHasNotes(row.key)) return false
        if (query === "") return true
        return fileLabel(row.file).toLowerCase().includes(query) || row.file.path.toLowerCase().includes(query)
      }),
    }))
    .filter((group) => group.files.length > 0)
})
const visibleTreeRows = computed(() => visibleTreeGroups.value.flatMap((group) => group.files))
const treeFiltered = computed(() => filterQuery.value !== "" || quickFilter.value !== "all" || hideReviewed.value)
const filterVisible = computed(() => mode.value === "turn" ? files.value.length >= 4 : treeCount.value >= 4)
const statusCounts = computed(() => {
  let added = 0
  let modified = 0
  let deleted = 0
  for (const group of treeGroups.value) {
    for (const row of group.files) {
      if (isAdded(row.file.status)) added++
      else if (row.file.status === "D") deleted++
      else modified++
    }
  }
  return { added, modified, deleted, kinds: [added, modified, deleted].filter((count) => count > 0).length }
})
const notesFileCount = computed(() => mode.value === "turn"
  ? files.value.filter(turnHasNotes).length
  : treeGroups.value.reduce((sum, group) => sum + group.files.filter((row) => treeHasNotes(row.key)).length, 0))
const quickFiltersVisible = computed(() => mode.value === "turn"
  ? notesFileCount.value > 0
  : statusCounts.value.kinds > 1 || notesFileCount.value > 0)
const quickFilterOptions = computed(() => {
  const list: Array<{ value: QuickFilter; label: string }> = [{ value: "all", label: t("sessionChanges.filterAll") }]
  if (mode.value === "tree") {
    if (statusCounts.value.added > 0) list.push({ value: "added", label: t("sessionChanges.filterAdded") })
    if (statusCounts.value.modified > 0) list.push({ value: "modified", label: t("sessionChanges.filterModified") })
    if (statusCounts.value.deleted > 0) list.push({ value: "deleted", label: t("sessionChanges.filterDeleted") })
  }
  if (notesFileCount.value > 0) list.push({ value: "notes", label: t("sessionChanges.withNotes", { count: notesFileCount.value }) })
  return list
})
watch(quickFilterOptions, (list) => {
  if (quickFilter.value !== "all" && !list.some((item) => item.value === quickFilter.value)) quickFilter.value = "all"
})
const allTreeOpen = computed(() => {
  const rows = visibleTreeRows.value
  return rows.length > 0 && rows.every((row) => row.open)
})
type ReviewedMark = { meta: string; content?: string }
const reviewed = ref<Record<string, ReviewedMark>>({})
const hideReviewed = ref(false)
const turnKey = (path: string): string => `turn:${path}`
const treeKey = (rowKey: string): string => `tree:${rowKey}`
function lineSignature(lines: readonly DiffLine[]): string {
  return lines.map((line) => `${line.sign}${line.line ?? ""}:${line.text}`).join("\n")
}
function turnSignature(file: { path: string; added: number; removed: number; edits: readonly FileEdit[] }): { meta: string; content: string } {
  return {
    meta: JSON.stringify([file.path, file.edits.length, file.added, file.removed]),
    content: file.edits.map((edit) => `${edit.key}:${edit.hidden}:${lineSignature(edit.lines)}`).join("\u0001"),
  }
}
function treeSignature(row: TreeRow): { meta: string; content?: string } {
  const meta = JSON.stringify([row.key, row.file.oldPath ?? "", row.file.status, row.file.added ?? null, row.file.removed ?? null, row.file.binary])
  const state = diffs.value[row.key]
  const lines = state?.status === "loaded" ? state.lines : undefined
  return lines === undefined ? { meta } : { meta, content: lineSignature(lines) }
}
const signatures = computed(() => {
  const map = new Map<string, { meta: string; content?: string }>()
  for (const file of files.value) map.set(turnKey(file.path), turnSignature(file))
  for (const group of treeGroups.value) {
    for (const row of group.files) map.set(treeKey(row.key), treeSignature(row))
  }
  return map
})
const reviewKeys = computed(() => mode.value === "turn"
  ? files.value.map((file) => turnKey(file.path))
  : treeGroups.value.flatMap((group) => group.files.map((row) => treeKey(row.key))))
const reviewDone = computed(() => reviewKeys.value.filter((key) => reviewed.value[key] !== undefined).length)
const reviewTotal = computed(() => reviewKeys.value.length)
const reviewPercent = computed(() => reviewTotal.value === 0 ? 0 : Math.min(100, Math.max(0, reviewDone.value / reviewTotal.value * 100)))
const activeChangeKey = ref<string>()
let lastJumpedKey: string | undefined
type ChangeSelection =
  | { key: string; kind: "turn"; file: { path: string } }
  | { key: string; kind: "tree"; row: TreeRow; staged: boolean }
const visibleChangeSelections = computed<ChangeSelection[]>(() => {
  if (mode.value === "turn") return visibleFiles.value.map((file) => ({ key: turnKey(file.path), kind: "turn", file }))
  return visibleTreeGroups.value.flatMap((group) => group.files.map((row) => ({ key: treeKey(row.key), kind: "tree", row, staged: group.staged })))
})
function filteredChangeSelections(): ChangeSelection[] {
  const query = filterQuery.value
  if (mode.value === "turn") {
    return files.value
      .filter((file) => query === "" || workspacePath(file.path, cwd.value).toLowerCase().includes(query) || file.path.toLowerCase().includes(query))
      .map((file) => ({ key: turnKey(file.path), kind: "turn" as const, file }))
  }
  return treeGroups.value.flatMap((group) => group.files
    .filter((row) => query === "" || fileLabel(row.file).toLowerCase().includes(query) || row.file.path.toLowerCase().includes(query))
    .map((row) => ({ key: treeKey(row.key), kind: "tree" as const, row, staged: group.staged })))
}
function allChangeSelections(): ChangeSelection[] {
  if (mode.value === "turn") return files.value.map((file) => ({ key: turnKey(file.path), kind: "turn", file }))
  return treeGroups.value.flatMap((group) => group.files.map((row) => ({ key: treeKey(row.key), kind: "tree", row, staged: group.staged })))
}
function unreviewedSelections(list: readonly ChangeSelection[]): ChangeSelection[] {
  return list.filter((item) => item.kind === "turn" ? !isTurnReviewed(item.file.path) : !isTreeReviewed(item.row.key))
}
function escapeSelector(value: string): string {
  if (typeof CSS !== "undefined" && typeof CSS.escape === "function") return CSS.escape(value)
  return value.replace(/["\\]/g, "\\$&")
}
function revealChange(key: string): void {
  activeChangeKey.value = key
  const selector = key.startsWith("turn:")
    ? `[data-path="${escapeSelector(key.slice("turn:".length))}"]`
    : `[data-tree-key="${escapeSelector(key.slice("tree:".length))}"]`
  void nextTick(() => body.value?.querySelector<HTMLElement>(selector)?.scrollIntoView?.({ block: "nearest" }))
}
/** The line being commented on, and the comment so far. */
const drafting = ref<{ key: string; file: string; lines: readonly DiffLine[]; index: number }>()
const draftText = ref("")
const draftField = ref<HTMLTextAreaElement[]>()
const fileMenu = ref<InstanceType<typeof FileContextMenu>>()
const body = ref<HTMLElement>()
const panel = ref<HTMLElement>()
const shortcutsWrap = ref<HTMLElement>()
watch(() => props.sessionId, () => {
  shortcutsOpen.value = false
  folded.value = {}
  reviewed.value = {}
  hideReviewed.value = false
  fileFilter.value = ""
  quickFilter.value = "all"
  activeChangeKey.value = undefined
  lastJumpedKey = undefined
  drafting.value = undefined
  mode.value = "turn"
  tree.value = undefined
  treeError.value = ""
  treeLoading.value = false
  expanded.value = {}
  diffs.value = {}
  pending.value = undefined
  treeDirectory = undefined
  loadedTreeRevision = undefined
  treeStale = false
  ++treeGeneration
  ++diffGeneration
  ++copyAllSeq
  copyingAllPatch.value = false
})
watch(mode, () => {
  activeChangeKey.value = undefined
  lastJumpedKey = undefined
  ++copyAllSeq
  copyingAllPatch.value = false
})
watch(visibleChangeSelections, (list) => {
  if (activeChangeKey.value !== undefined && !list.some((item) => item.key === activeChangeKey.value)) activeChangeKey.value = undefined
})
function ensureTurnHistoryLoaded(): void {
  if (!panelActive || mode.value !== "turn") return
  if (view.value?.status === "ready" && !view.value.syncing && view.value.hasOlder && !view.value.loadingOlder && !view.value.olderError) {
    void chat.loadOlder(props.sessionId, 1)
  }
}
watch(() => [props.sessionId, view.value?.status, view.value?.syncing, view.value?.hasOlder, view.value?.loadingOlder, mode.value] as const, () => {
  ensureTurnHistoryLoaded()
}, { immediate: true })
// The file asked for is taken once its changes have loaded: unfolded and scrolled to.
watch(() => [panes.changesTarget, files.value, view.value?.status, view.value?.loadingOlder, view.value?.hasOlder] as const, ([target]) => {
  if (target?.sessionId !== props.sessionId || view.value?.status !== "ready") return
  if (mode.value !== "turn") mode.value = "turn"
  ensureTurnHistoryLoaded()
  if (view.value.loadingOlder || (view.value.hasOlder && !view.value.olderError)) return
  panes.changesTarget = undefined
  fileFilter.value = ""
  const wanted = workspacePath(target.path, cwd.value).replace(/^(\.\/)+/, "")
  // A path written another way, such as through a linked folder, still finds the one changed file of its name.
  const name = wanted.split("/").at(-1)
  const named = files.value.filter((candidate) => candidate.path.split("/").at(-1) === name)
  const file = files.value.find((candidate) => workspacePath(candidate.path, cwd.value) === wanted) ?? (named.length === 1 ? named[0] : undefined)
  if (file === undefined) return
  if (hideReviewed.value && isTurnReviewed(file.path)) hideReviewed.value = false
  if (quickFilter.value !== "all") quickFilter.value = "all"
  folded.value = { ...folded.value, [file.path]: false }
  void nextTick(() => body.value?.querySelector(`[data-path="${escapeSelector(file.path)}"]`)?.scrollIntoView({ block: "start" }))
}, { immediate: true })
watch(filterVisible, (shown) => { if (!shown) fileFilter.value = "" })

function errorMessage(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

function diffKey(staged: boolean, path: string): string {
  return `${staged ? "staged" : "unstaged"}:${path}`
}

function statusLabel(status: string): string {
  return status === "?" ? "U" : status
}

function statusTone(status: string): string | undefined {
  if (status === "A") return "success"
  if (status === "D") return "danger"
  if (status === "M" || status === "?" || status === "U") return "warning"
  return "primary"
}

function fileLabel(file: GitChangedFile): string {
  return file.oldPath === undefined ? file.path : `${file.oldPath} → ${file.path}`
}

const PROMPT_DIFF_LIMIT = 12_000

function clipPromptDiff(text: string): string {
  return text.length <= PROMPT_DIFF_LIMIT ? text : `${text.slice(0, PROMPT_DIFF_LIMIT)}\n${t("diff.promptTruncated")}`
}

function mentionFor(path: string, base?: string): string {
  const absolute = absolutePath(path, base)
  return fileLink(`@${workspacePath(path, cwd.value)}`, absolute)
}

function hunkFilePatch(file: GitChangedFile, hunk: { header: string; patch: string }): string {
  const oldHeader = file.status === "A" || file.status === "?" ? "/dev/null" : `a/${file.path}`
  const newHeader = file.status === "D" ? "/dev/null" : `b/${file.path}`
  const body = hunk.patch.endsWith("\n") ? hunk.patch : `${hunk.patch}\n`
  return `--- ${oldHeader}\n+++ ${newHeader}\n${body}`
}

function hunkActionsFor(group: TreeGroup, row: TreeRow): ("stage" | "unstage" | "discard")[] {
  if (!git.applyPatchAvailable || group.key === "untracked" || row.file.status === "?" || row.file.status === "R" || row.file.status === "C" || row.file.status === "U" || row.file.oldPath !== undefined || row.file.binary || row.diff?.diff?.truncated === true) return []
  return group.staged ? ["unstage"] : ["stage", "discard"]
}

function askAiHunk(row: TreeRow, hunk: { header: string; patch: string }): void {
  const base = tree.value?.root
  ui.requestComposerInsert(props.sessionId, `${mentionFor(row.file.path, base)}\n${t("diff.askHunkPrompt")}\n\n${fencedBlock(clipPromptDiff(mask.value(hunkFilePatch(row.file, hunk))), "diff")}`)
}

function askAiReviewTurn(file: { path: string; edits: readonly FileEdit[] }): void {
  const body = file.edits.map((edit) => unifiedHunks(edit.lines)).join("")
  if (body.trim() === "") {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  const patch = `${unifiedHeader(file.path)}${body}`
  ui.requestComposerInsert(props.sessionId, `${mentionFor(file.path)}\n${t("diff.askFileReviewPrompt")}\n\n${fencedBlock(clipPromptDiff(mask.value(patch)), "diff")}`)
}

async function askAiReviewTree(row: TreeRow, staged: boolean): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const base = tree.value?.root
  if (directory === undefined) return
  const cached = diffs.value[row.key]
  let text = cached?.status === "loaded" ? cached.diff?.diff ?? "" : ""
  if (text === "") {
    try {
      text = (await git.diff(directory, row.file.path, staged)).diff
    } catch (cause) {
      if (!unmounted && props.sessionId === sessionId) toast.push({ tone: "danger", title: errorMessage(cause) })
      return
    }
    if (unmounted || props.sessionId !== sessionId || cwd.value !== directory) return
  }
  if (text.trim() === "") {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  ui.requestComposerInsert(sessionId, `${mentionFor(row.file.path, base)}\n${t("diff.askFileReviewPrompt")}\n\n${fencedBlock(clipPromptDiff(mask.value(text)), "diff")}`)
}

async function applyHunk(row: TreeRow, mode: "stage" | "unstage", hunk: { header: string; patch: string }): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  if (unmounted || directory === undefined || !git.applyPatchAvailable || pending.value !== undefined || connection.phase !== "connected") return
  pending.value = `hunk:${mode}:${row.file.path}`
  try {
    await git.applyPatch(directory, row.file.path, hunkFilePatch(row.file, hunk), mode)
    if (unmounted || props.sessionId !== sessionId || cwd.value !== directory) return
    await loadTree()
  } catch (cause) {
    if (!unmounted && props.sessionId === sessionId) toast.push({ tone: "danger", title: t(mode === "stage" ? "git.stageFailed" : "git.unstageFailed"), description: errorMessage(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) pending.value = undefined
  }
}

async function discardHunk(row: TreeRow, hunk: { header: string; patch: string }): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  if (unmounted || directory === undefined || !git.applyPatchAvailable || pending.value !== undefined || connection.phase !== "connected") return
  if (!await confirm.value?.open(t("diff.discardHunkConfirm", { path: row.file.path }), { confirmLabel: t("git.discard"), variant: "danger" })) return
  if (unmounted || props.sessionId !== sessionId || cwd.value !== directory || pending.value !== undefined || connection.phase !== "connected") return
  pending.value = `hunk:discard:${row.file.path}`
  try {
    await git.applyPatch(directory, row.file.path, hunkFilePatch(row.file, hunk), "discard")
    if (unmounted || props.sessionId !== sessionId || cwd.value !== directory) return
    const openTabs = filesStore.bySession[sessionId] ?? []
    const normRel = row.file.path.replace(/\\/g, "/").replace(/^\/+/, "")
    const normDir = directory.replace(/\\/g, "/").replace(/\/+$/, "")
    const normRoot = (tree.value?.root ?? directory).replace(/\\/g, "/").replace(/\/+$/, "")
    const full = `${normRoot}/${normRel}`
    for (const tab of openTabs) {
      const normTab = tab.path.replace(/\\/g, "/")
      if (normTab === full || (normRoot === normDir && normTab === normRel)) {
        void filesStore.reload(sessionId, tab.path)
      }
    }
    toast.push({ tone: "success", title: t("git.discarded"), description: row.file.path })
    await loadTree()
  } catch (cause) {
    if (!unmounted && props.sessionId === sessionId) toast.push({ tone: "danger", title: t("git.discardFailed"), description: errorMessage(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) pending.value = undefined
  }
}

function toggleAllFold(): void {
  const next = { ...folded.value }
  if (allFolded.value) for (const file of visibleFiles.value) next[file.path] = false
  else for (const file of visibleFiles.value) next[file.path] = true
  folded.value = next
}

const DIFF_LOAD_CONCURRENCY = 4
async function loadDiffsLimited(tasks: readonly (() => Promise<void>)[]): Promise<void> {
  let next = 0
  const worker = async (): Promise<void> => {
    while (next < tasks.length) await tasks[next++]!()
  }
  await Promise.all(Array.from({ length: Math.min(DIFF_LOAD_CONCURRENCY, tasks.length) }, () => worker()))
}

function toggleAllTree(): void {
  const next = { ...expanded.value }
  if (allTreeOpen.value) {
    for (const row of visibleTreeRows.value) next[row.key] = false
    expanded.value = next
    return
  }
  const loads: Array<() => Promise<void>> = []
  for (const group of visibleTreeGroups.value) {
    for (const row of group.files) {
      next[row.key] = true
      const state = diffs.value[row.key]
      if (state === undefined || state.status === "failed" || state.error !== undefined) {
        loads.push(() => loadDiff(row.key, group.staged, row.file.path))
      }
    }
  }
  expanded.value = next
  if (loads.length > 0) void loadDiffsLimited(loads)
}

function clearFileFilter(): void {
  fileFilter.value = ""
}

function showMode(next: "turn" | "tree"): void {
  mode.value = next
}

function absolutePath(path: string, base?: string): string {
  if (path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path)) return path
  const root = (base ?? cwd.value ?? "").replace(/\/+$/, "")
  const relative = path.replace(/^(\.\/)+/, "")
  return root === "" ? relative : `${root}/${relative}`
}

async function openInFiles(path: string, base?: string, line?: number): Promise<void> {
  const sessionId = props.sessionId
  try {
    const target = absolutePath(path, base)
    const opened = await filesStore.open(sessionId, target, line === undefined ? undefined : { line }, true)
    if (unmounted || !panelActive || props.sessionId !== sessionId) return
    if (opened) panes.show(sessionId, "files")
    else toast.push({ tone: "danger", title: t("chat.openFailed"), description: target })
  } catch (cause) {
    if (unmounted || !panelActive || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: errorMessage(cause) })
  }
}

function applyTree(found: GitChanges): void {
  const entries = new Map<string, { staged: boolean; path: string }>()
  const add = (staged: boolean, files: readonly GitChangedFile[]): void => {
    for (const file of files) entries.set(diffKey(staged, file.path), { staged, path: file.path })
  }
  add(true, found.staged)
  add(false, found.unstaged)
  add(false, found.untracked)
  tree.value = found
  treeError.value = ""
  ++diffGeneration
  const nextExpanded: Record<string, boolean> = {}
  const reload: Array<{ staged: boolean; path: string }> = []
  for (const [key, open] of Object.entries(expanded.value)) {
    if (open !== true) continue
    const entry = entries.get(key)
    if (entry === undefined) continue
    nextExpanded[key] = true
    // A refreshed tree can describe edited content with the same line counts, so cached diffs are reloaded.
    reload.push(entry)
  }
  expanded.value = nextExpanded
  diffs.value = {}
  if (reload.length > 0) {
    if (panelActive) {
      void loadDiffsLimited(reload.map((entry) => () => loadDiff(diffKey(entry.staged, entry.path), entry.staged, entry.path)))
    } else {
      treeStale = true
    }
  }
}

async function loadTree(): Promise<void> {
  const directory = cwd.value
  if (unmounted || directory === undefined || !git.changesAvailable) return
  if (!panelActive) {
    treeStale = true
    return
  }
  const key = normalizeDirectory(directory)
  const revision = git.changesRevision[key] ?? 0
  const request = ++treeGeneration
  treeLoading.value = true
  treeError.value = ""
  try {
    const found = await git.changes(directory)
    if (request !== treeGeneration) return
    treeDirectory = directory
    loadedTreeRevision = revision
    treeStale = (git.changesRevision[key] ?? 0) !== revision
    applyTree(found)
  } catch (cause) {
    if (request !== treeGeneration) return
    treeError.value = errorMessage(cause)
  } finally {
    if (request === treeGeneration) {
      treeLoading.value = false
      if (treeStale && panelActive) {
        treeStale = false
        void loadTree()
      }
    }
  }
}

async function loadDiff(key: string, staged: boolean, path: string): Promise<void> {
  const directory = cwd.value
  if (directory === undefined) return
  const request = diffGeneration
  diffs.value = { ...diffs.value, [key]: { status: "loading" } }
  try {
    const diff = await git.diff(directory, path, staged)
    if (request !== diffGeneration) return
    diffs.value = { ...diffs.value, [key]: { status: "loaded", diff, lines: parseGitDiff(diff.diff) } }
  } catch (cause) {
    if (request !== diffGeneration) return
    diffs.value = { ...diffs.value, [key]: { status: "failed", error: errorMessage(cause) } }
  }
}

function toggleDiff(staged: boolean, file: GitChangedFile): void {
  const key = diffKey(staged, file.path)
  const open = expanded.value[key] !== true
  expanded.value = { ...expanded.value, [key]: open }
  if (!open || (diffs.value[key] !== undefined && diffs.value[key]?.status !== "failed")) return
  void loadDiff(key, staged, file.path)
}

function toggleTurnFold(file: { path: string }): void {
  activeChangeKey.value = turnKey(file.path)
  folded.value = { ...folded.value, [file.path]: !isTurnFolded(file.path) }
}

function toggleTreeRow(staged: boolean, row: TreeRow): void {
  activeChangeKey.value = treeKey(row.key)
  toggleDiff(staged, row.file)
}

watch(signatures, (current) => {
  let changed = false
  const next: Record<string, ReviewedMark> = {}
  for (const [key, mark] of Object.entries(reviewed.value)) {
    const now = current.get(key)
    if (now === undefined || now.meta !== mark.meta) {
      changed = true
      continue
    }
    if (mark.content !== undefined && now.content !== undefined && mark.content !== now.content) {
      changed = true
      continue
    }
    if (mark.content === undefined && now.content !== undefined) {
      next[key] = { meta: mark.meta, content: now.content }
      changed = true
      continue
    }
    next[key] = mark
  }
  if (changed) reviewed.value = next
})

function isTurnReviewed(path: string): boolean {
  return reviewed.value[turnKey(path)] !== undefined
}

function isTreeReviewed(rowKey: string): boolean {
  return reviewed.value[treeKey(rowKey)] !== undefined
}

function setReviewed(key: string, checked: boolean, collapse?: () => void): void {
  if (!checked) {
    const { [key]: _, ...rest } = reviewed.value
    reviewed.value = rest
    return
  }
  const signature = signatures.value.get(key)
  reviewed.value = {
    ...reviewed.value,
    [key]: signature === undefined ? { meta: "" } : { meta: signature.meta, ...(signature.content === undefined ? {} : { content: signature.content }) },
  }
  collapse?.()
}

function toggleTurnReviewed(file: { path: string }, checked: boolean): void {
  setReviewed(turnKey(file.path), checked, () => { folded.value = { ...folded.value, [file.path]: true } })
}

function toggleTreeReviewed(row: TreeRow, checked: boolean): void {
  setReviewed(treeKey(row.key), checked, () => { if (expanded.value[row.key] === true) expanded.value = { ...expanded.value, [row.key]: false } })
}

function resetReviewed(): void {
  const keys = new Set(reviewKeys.value)
  const next: Record<string, ReviewedMark> = {}
  for (const [key, value] of Object.entries(reviewed.value)) {
    if (!keys.has(key)) next[key] = value
  }
  reviewed.value = next
  hideReviewed.value = false
  lastJumpedKey = undefined
}

function focusChangeSelection(item: ChangeSelection): void {
  if (item.kind === "turn") {
    folded.value = { ...folded.value, [item.file.path]: false }
  } else {
    expanded.value = { ...expanded.value, [item.row.key]: true }
    if (diffs.value[item.row.key] === undefined || diffs.value[item.row.key]?.status === "failed") {
      void loadDiff(item.row.key, item.staged, item.row.file.path)
    }
  }
  revealChange(item.key)
}

function jumpNextUnreviewed(afterKey?: string): void {
  let candidates = unreviewedSelections(visibleChangeSelections.value)
  if (candidates.length === 0) {
    const all = unreviewedSelections(allChangeSelections())
    if (all.length === 0) {
      activeChangeKey.value = undefined
      return
    }
    if (fileFilter.value !== "" || quickFilter.value !== "all") {
      fileFilter.value = ""
      quickFilter.value = "all"
      lastJumpedKey = undefined
    }
    candidates = unreviewedSelections(visibleChangeSelections.value)
    if (candidates.length === 0) candidates = all
  }
  let target: ChangeSelection | undefined
  if (afterKey !== undefined) {
    const ordered = filteredChangeSelections()
    const candidateKeys = new Set(candidates.map((item) => item.key))
    const start = ordered.findIndex((item) => item.key === afterKey)
    if (start !== -1) {
      for (let offset = 1; offset <= ordered.length; offset++) {
        const item = ordered[(start + offset) % ordered.length]
        if (item !== undefined && candidateKeys.has(item.key)) {
          target = item
          break
        }
      }
    }
  }
  if (target === undefined) {
    if (lastJumpedKey === undefined) target = candidates[0]
    else {
      const index = candidates.findIndex((item) => item.key === lastJumpedKey)
      target = candidates[(index + 1) % candidates.length]
    }
  }
  if (target === undefined) return
  lastJumpedKey = target.key
  focusChangeSelection(target)
}

function selectedChange(allowDefault = true): ChangeSelection | undefined {
  const list = visibleChangeSelections.value
  if (list.length === 0) return undefined
  const current = activeChangeKey.value === undefined ? undefined : list.find((item) => item.key === activeChangeKey.value)
  if (current !== undefined) return current
  if (!allowDefault) return undefined
  const first = list[0]!
  activeChangeKey.value = first.key
  return first
}

function moveActiveChange(step: 1 | -1): void {
  const list = visibleChangeSelections.value
  if (list.length === 0) return
  const current = list.findIndex((item) => item.key === activeChangeKey.value)
  const next = current === -1
    ? list[step === 1 ? 0 : list.length - 1]!
    : list[(current + step + list.length) % list.length]!
  revealChange(next.key)
}

function toggleSelectedReviewedChange(): void {
  const item = selectedChange()
  if (item === undefined) return
  if (item.kind === "turn") {
    const checked = !isTurnReviewed(item.file.path)
    toggleTurnReviewed(item.file, checked)
    if (checked) jumpNextUnreviewed(item.key)
    return
  }
  const checked = !isTreeReviewed(item.row.key)
  toggleTreeReviewed(item.row, checked)
  if (checked) jumpNextUnreviewed(item.key)
}

function toggleSelectedChangeFold(): void {
  const item = selectedChange()
  if (item === undefined) return
  if (item.kind === "turn") {
    folded.value = { ...folded.value, [item.file.path]: !isTurnFolded(item.file.path) }
    return
  }
  toggleDiff(item.staged, item.row.file)
}

function openSelectedChange(): void {
  const item = selectedChange()
  if (item === undefined) return
  if (item.kind === "turn") void openInFiles(item.file.path)
  else void openInFiles(item.row.file.path, tree.value?.root)
}

const shortcutsOpen = ref(false)
watch(shortcutsOpen, (open, _prev, onCleanup) => {
  if (!open || typeof document === "undefined") return
  const onPointerDown = (event: PointerEvent) => {
    const target = event.target
    if (target instanceof Node && shortcutsWrap.value?.contains(target)) return
    shortcutsOpen.value = false
  }
  const onKeydown = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || event.isComposing || recentlyComposing()) return
    event.preventDefault()
    event.stopPropagation()
    shortcutsOpen.value = false
  }
  document.addEventListener("pointerdown", onPointerDown, true)
  document.addEventListener("keydown", onKeydown, true)
  onCleanup(() => {
    document.removeEventListener("pointerdown", onPointerDown, true)
    document.removeEventListener("keydown", onKeydown, true)
  })
})
const activeTurnEditIndex = ref(-1)
watch(activeChangeKey, () => { activeTurnEditIndex.value = -1 })
const diffRefs = new Map<string, InstanceType<typeof DiffLines>>()
function trackDiffRef(key: string, instance: unknown): void {
  if (instance === null || instance === undefined) diffRefs.delete(key)
  else diffRefs.set(key, instance as InstanceType<typeof DiffLines>)
}
function activeTurnViewers(path: string): InstanceType<typeof DiffLines>[] {
  const file = visibleFiles.value.find((candidate) => candidate.path === path)
  if (file === undefined) return []
  const viewers: InstanceType<typeof DiffLines>[] = []
  for (const edit of file.edits) {
    const viewer = diffRefs.get(`${turnKey(file.path)}:${edit.key}`)
    if (viewer !== undefined) viewers.push(viewer)
  }
  return viewers
}
function activeDiffViewer(): InstanceType<typeof DiffLines> | undefined {
  const item = selectedChange()
  if (item === undefined) return undefined
  if (item.kind === "tree") return diffRefs.get(treeKey(item.row.key))
  const viewers = activeTurnViewers(item.file.path)
  if (viewers.length === 0) return undefined
  const index = activeTurnEditIndex.value
  return index >= 0 && index < viewers.length ? viewers[index] : viewers[0]
}
function moveActiveHunk(step: 1 | -1): void {
  const item = selectedChange()
  if (item === undefined) return
  if (item.kind === "tree") {
    diffRefs.get(treeKey(item.row.key))?.goToHunk(step)
    return
  }
  const viewers = activeTurnViewers(item.file.path)
  if (viewers.length === 0) return
  if (viewers.length === 1) {
    if (!viewers[0]!.goToHunk(step)) viewers[0]!.scrollToSelf()
    activeTurnEditIndex.value = 0
    return
  }
  let index = activeTurnEditIndex.value
  if (index < 0 || index >= viewers.length) {
    index = step === 1 ? 0 : viewers.length - 1
    activeTurnEditIndex.value = index
    const viewer = viewers[index]!
    viewer.resetHunk()
    if (!viewer.goToHunk(step, { wrap: false })) viewer.scrollToSelf()
    return
  }
  if (viewers[index]!.goToHunk(step, { wrap: false })) return
  const next = (index + step + viewers.length) % viewers.length
  activeTurnEditIndex.value = next
  const viewer = viewers[next]!
  viewer.resetHunk()
  if (!viewer.goToHunk(step, { wrap: false })) viewer.scrollToSelf()
}
function stageSelectedChange(stage: boolean): void {
  const item = selectedChange()
  if (item === undefined || item.kind !== "tree") return
  if (stage && !item.staged) void stageFile(item.row.file)
  else if (!stage && item.staged) void unstageFile(item.row.file)
}

const onPanelKeydown = useDiffListKeyboard({
  root: panel,
  disabled: () => drafting.value !== undefined,
  helpOpen: shortcutsOpen,
  onMoveFile: moveActiveChange,
  onMoveHunk: moveActiveHunk,
  onStage: () => stageSelectedChange(true),
  onUnstage: () => stageSelectedChange(false),
  onToggleReviewed: toggleSelectedReviewedChange,
  onToggleDiffMode: () => activeDiffViewer()?.toggleMode(),
  onToggleWrap: () => activeDiffViewer()?.toggleWrap(),
  onToggleChangesOnly: () => activeDiffViewer()?.toggleChangesOnly(),
  onToggleFold: toggleSelectedChangeFold,
  onOpen: openSelectedChange,
  onToggleHelp: () => { shortcutsOpen.value = !shortcutsOpen.value },
})

function unifiedHunks(lines: readonly DiffLine[]): string {
  const hunks: string[] = []
  let pending: DiffLine[] = []
  let lastOld: number | undefined
  let lastNew: number | undefined
  const flush = (): void => {
    const body = pending
    pending = []
    if (body.length === 0 || !body.some((line) => line.sign !== " ")) return
    const firstOld = body.find((line) => line.sign !== "+")
    const firstNew = body.find((line) => line.sign !== "-")
    const oldCount = body.filter((line) => line.sign !== "+").length
    const newCount = body.filter((line) => line.sign !== "-").length
    const oldStart = oldCount === 0 ? 0 : firstOld?.oldLine ?? firstOld?.line ?? 1
    const newStart = newCount === 0 ? 0 : firstNew?.line ?? 1
    hunks.push(`@@ -${oldStart},${oldCount} +${newStart},${newCount} @@\n${body.map((line) => `${line.sign}${line.text}`).join("\n")}\n`)
  }
  for (const line of lines) {
    const oldNumber = line.sign === "+" ? undefined : line.sign === " " ? line.oldLine ?? line.line : line.line
    const newNumber = line.sign === "-" ? undefined : line.line
    const oldJump = lastOld !== undefined && oldNumber !== undefined && oldNumber !== lastOld + 1
    const newJump = lastNew !== undefined && newNumber !== undefined && newNumber !== lastNew + 1
    if (line.header !== undefined || line.omitted !== undefined || oldJump || newJump) {
      flush()
      lastOld = undefined
      lastNew = undefined
    }
    if (line.header !== undefined || line.omitted !== undefined) continue
    pending.push(line)
    if (oldNumber !== undefined) lastOld = oldNumber
    if (newNumber !== undefined) lastNew = newNumber
  }
  flush()
  return hunks.join("")
}

function unifiedHeader(path: string): string {
  const name = workspacePath(path, cwd.value).replace(/^(\.\/)+/, "")
  return `--- a/${name}\n+++ b/${name}\n`
}

function unifiedDiffText(path: string, lines: readonly DiffLine[]): string {
  return `${unifiedHeader(path)}${unifiedHunks(lines)}`
}

async function copyDiff(text: string): Promise<void> {
  try {
    await copyText(mask.value(text))
    if (!unmounted) toast.push({ tone: "success", title: t("sessionChanges.diffCopied") })
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed"), description: errorMessage(cause) })
  }
}

function copyTurnDiff(file: { path: string; edits: readonly FileEdit[] }): void {
  const body = file.edits.map((edit) => unifiedHunks(edit.lines)).join("")
  void copyDiff(`${unifiedHeader(file.path)}${body}`)
}

async function copyTreeDiff(row: TreeRow, staged: boolean): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const generation = diffGeneration
  if (unmounted || directory === undefined) return
  const cached = diffs.value[row.key]
  let diff = cached?.status === "loaded" ? cached.diff : undefined
  if (diff === undefined) {
    try {
      diff = await git.diff(directory, row.file.path, staged)
    } catch (cause) {
      if (!unmounted && props.sessionId === sessionId && cwd.value === directory && generation === diffGeneration) {
        toast.push({ tone: "danger", title: t("sessionChanges.copyDiffFailed"), description: errorMessage(cause) })
      }
      return
    }
  }
  if (unmounted || props.sessionId !== sessionId || cwd.value !== directory || generation !== diffGeneration) return
  if (diff.diff !== "") {
    await copyDiff(diff.diff)
    return
  }
  const lines = cached?.lines ?? []
  if (lines.length === 0) {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  await copyDiff(unifiedDiffText(row.file.path, lines))
}

async function runAction(action: "stage" | "unstage", options: { paths?: string[]; all?: boolean }, key: string): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  if (unmounted || directory === undefined || pending.value !== undefined || connection.phase !== "connected") return
  pending.value = key
  try {
    const apply = (opts: { paths?: string[]; all?: boolean }) => action === "stage" ? git.stage(directory, opts) : git.unstage(directory, opts)
    if (options.paths !== undefined && options.paths.length > 0) {
      await runStageBatched(options.paths, async (batch) => {
        if (unmounted || props.sessionId !== sessionId || cwd.value !== directory) return
        await apply({ paths: batch })
      })
    } else {
      await apply(options)
    }
    if (unmounted || props.sessionId !== sessionId || cwd.value !== directory) return
    await loadTree()
  } catch (cause) {
    if (!unmounted && props.sessionId === sessionId) toast.push({ tone: "danger", title: t(action === "stage" ? "git.stageFailed" : "git.unstageFailed"), description: errorMessage(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) pending.value = undefined
  }
}

function stageFile(file: GitChangedFile): void {
  void runAction("stage", { paths: [file.path] }, `stage:${file.path}`)
}

function unstageFile(file: GitChangedFile): void {
  void runAction("unstage", { paths: [file.path] }, `unstage:${file.path}`)
}

function groupAction(group: TreeGroup): void {
  const paths = group.files.map((row) => row.file.path)
  if (paths.length === 0) return
  const useAll = group.key === "staged" && !treeFiltered.value && tree.value?.truncated === true
  void runAction(group.action, useAll ? { all: true } : { paths }, `${group.action}:${group.key}`)
}

watch(treeModeAvailable, (available) => { if (!available && mode.value === "tree") mode.value = "turn" })
watch([mode, treeModeAvailable, cwd, () => connection.phase] as const, ([current, available, directory, phase]) => {
  if (!available || directory === undefined || phase !== "connected") return
  if (current === "tree" || tree.value === undefined || treeDirectory !== directory) void loadTree()
}, { immediate: true })
watch(running, (now, before) => {
  if (before && !now && treeModeAvailable.value && connection.phase === "connected") void loadTree()
})

onDeactivated(() => {
  panelActive = false
  shortcutsOpen.value = false
  ++diffGeneration
  ++copyAllSeq
  copyingAllPatch.value = false
  const next = { ...diffs.value }
  let pruned = false
  for (const [key, state] of Object.entries(next)) {
    if (state.status === "loading") {
      delete next[key]
      pruned = true
    }
  }
  if (pruned) diffs.value = next
})
onActivated(() => {
  panelActive = true
  ensureTurnHistoryLoaded()
  const directory = cwd.value
  if (directory === undefined || !git.changesAvailable || connection.phase !== "connected") return
  const currentRevision = git.changesRevision[normalizeDirectory(directory)] ?? 0
  const needsRefresh = treeStale || treeDirectory !== directory || loadedTreeRevision !== currentRevision
  if (!needsRefresh) {
    const loads: Array<() => Promise<void>> = []
    for (const group of treeGroups.value) {
      for (const row of group.files) {
        if (expanded.value[row.key] === true && diffs.value[row.key] === undefined) {
          loads.push(() => loadDiff(row.key, group.staged, row.file.path))
        }
      }
    }
    if (loads.length > 0) void loadDiffsLimited(loads)
    return
  }
  if (treeLoading.value) {
    if (treeStale || (loadedTreeRevision !== undefined && loadedTreeRevision !== currentRevision)) treeStale = true
    return
  }
  treeStale = false
  void loadTree()
})
onBeforeUnmount(() => {
  unmounted = true
  panelActive = false
  treeStale = false
  ++treeGeneration
  ++diffGeneration
})

function noteKey(edit: FileEdit, index: number): string {
  return `${edit.key}:${index}`
}

function treeNoteKey(rowKey: string, index: number): string {
  return `${rowKey}:${index}`
}

function noteByKey(key: string): ReviewNote | undefined {
  return notes.value.find((note) => note.key === key)
}

function marked(edit: FileEdit): Set<number> {
  return new Set(edit.lines.flatMap((_, index) => {
    const key = noteKey(edit, index)
    return noteByKey(key) || drafting.value?.key === key ? [index] : []
  }))
}

function treeMarked(rowKey: string, lines: readonly DiffLine[]): Set<number> {
  return new Set(lines.flatMap((_, index) => {
    const key = treeNoteKey(rowKey, index)
    return noteByKey(key) || drafting.value?.key === key ? [index] : []
  }))
}

function pick(file: string, key: string, lines: readonly DiffLine[], index: number): void {
  drafting.value = { key, file, lines, index }
  draftText.value = noteByKey(key)?.note ?? ""
  void nextTick(() => draftField.value?.[0]?.focus())
}

function pickEdit(path: string, edit: FileEdit, index: number): void {
  pick(workspacePath(path, cwd.value), noteKey(edit, index), edit.lines, index)
}

function pickTree(row: TreeRow, index: number): void {
  const lines = row.diff?.lines ?? []
  if (index < 0 || index >= lines.length) return
  pick(row.file.path, treeNoteKey(row.key, index), lines, index)
}

function saveNote(): void {
  const draft = drafting.value
  const note = draftText.value.trim()
  if (draft === undefined) return
  if (note === "") ui.removeReviewNote(props.sessionId, draft.key)
  else {
    const line = draft.lines[draft.index]!
    ui.addReviewNote(props.sessionId, { key: draft.key, file: draft.file, ...(line.line === undefined ? {} : { line: line.line }), removed: line.sign === "-", code: line.text, note })
  }
  drafting.value = undefined
}

function onNoteKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    drafting.value = undefined
    return
  }
  if (event.key !== "Enter") return
  if (event.shiftKey && !event.metaKey && !event.ctrlKey) return
  if (event.altKey) return
  event.preventDefault()
  saveNote()
}

function onFilterKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  event.preventDefault()
  event.stopPropagation()
  clearFileFilter()
}

/** One message for the composer: each comment with where it is and the line it is on. */
function reviewMessage(): string {
  const items = notes.value.map((note, index) => {
    const place = `${note.file}${note.line === undefined ? "" : `:${note.line}`}${note.removed ? t("review.removedLine") : ""}`
    const snippet = mask.value(note.code.trim())
    const code = snippet === "" ? "" : `\n   > ${snippet}`
    return `${index + 1}. ${place} —— ${note.note}${code}`
  })
  return `${t("review.intro")}\n\n${items.join("\n")}`
}

function putIntoComposer(): void {
  if (notes.value.length === 0) return
  ui.requestComposerInsert(props.sessionId, reviewMessage())
  ui.clearReviewNotes(props.sessionId)
}

const reviewedUnstagedPaths = computed(() => {
  if (mode.value !== "tree" || tree.value === undefined) return []
  const paths = new Set<string>()
  for (const group of treeGroups.value) {
    if (group.action !== "stage") continue
    for (const row of group.files) {
      if (reviewed.value[treeKey(row.key)] !== undefined) paths.add(row.file.path)
    }
  }
  return [...paths]
})

function buildVisiblePatch(): string {
  const parts: string[] = []
  if (mode.value === "turn") {
    for (const file of visibleFiles.value) {
      const body = file.edits.map((edit) => unifiedHunks(edit.lines)).join("")
      if (body !== "") parts.push(`${unifiedHeader(file.path)}${body}`)
    }
    return parts.join("")
  }
  for (const group of visibleTreeGroups.value) {
    for (const row of group.files) {
      const state = diffs.value[row.key]
      if (state?.status !== "loaded") continue
      const raw = state.diff?.diff ?? ""
      if (raw !== "") {
        parts.push(raw.endsWith("\n") ? raw : `${raw}\n`)
        continue
      }
      const lines = state.lines ?? []
      if (lines.length > 0) parts.push(unifiedDiffText(row.file.path, lines))
    }
  }
  return parts.join("")
}

async function stageReviewed(): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const paths = reviewedUnstagedPaths.value
  if (unmounted || directory === undefined || paths.length === 0 || pending.value !== undefined || connection.phase !== "connected") return
  pending.value = "stage-reviewed"
  try {
    await runStageBatched(paths, async (batch) => {
      if (unmounted || props.sessionId !== sessionId || cwd.value !== directory) return
      await git.stage(directory, { paths: batch })
    })
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: "success", title: t("sessionChanges.stageReviewedDone", { count: paths.length }, paths.length) })
    if (panelActive && cwd.value === directory) await loadTree()
  } catch (cause) {
    if (!unmounted && props.sessionId === sessionId) toast.push({ tone: "danger", title: t("git.stageFailed"), description: errorMessage(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) pending.value = undefined
  }
}

const copyingAllPatch = ref(false)
const canCopyAllPatch = computed(() => mode.value === "turn"
  ? visibleFiles.value.some((file) => file.edits.some((edit) => edit.lines.length > 0))
  : visibleTreeRows.value.length > 0)

async function copyAllPatch(): Promise<void> {
  if (copyingAllPatch.value) return
  const generation = diffGeneration
  const seq = ++copyAllSeq
  const startMode = mode.value
  const stale = (): boolean =>
    unmounted || !panelActive || generation !== diffGeneration || seq !== copyAllSeq || mode.value !== startMode
  if (startMode === "tree") {
    const loads: Array<() => Promise<void>> = []
    for (const group of visibleTreeGroups.value) {
      for (const row of group.files) {
        if (row.file.binary || diffs.value[row.key]?.status === "loaded") continue
        loads.push(async () => {
          if (stale()) return
          await loadDiff(row.key, group.staged, row.file.path)
        })
      }
    }
    if (loads.length > 0) {
      copyingAllPatch.value = true
      try {
        await loadDiffsLimited(loads)
      } finally {
        if (!unmounted && seq === copyAllSeq) copyingAllPatch.value = false
      }
      if (stale()) return
    }
  }
  const patch = buildVisiblePatch()
  if (patch === "") {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  await copyDiff(patch)
}

function toggleShortcutLegend(): void {
  shortcutsOpen.value = !shortcutsOpen.value
}
</script>

<template>
  <div ref="panel" class="changes-panel" role="region" :aria-label="t('sessionChanges.title')" tabindex="0" @keydown="onPanelKeydown">
    <header v-if="files.length || treeModeAvailable" class="changes-header">
      <div class="changes-header-main">
        <div v-if="treeModeAvailable" class="ui-segmented changes-mode" role="group" :aria-label="t('sessionChanges.mode')">
          <button type="button" :aria-pressed="mode === 'turn'" @click="showMode('turn')">{{ t("sessionChanges.turnEdits") }} ({{ files.length }})</button>
          <button type="button" :aria-pressed="mode === 'tree'" @click="showMode('tree')">{{ t("sessionChanges.workingTree") }} ({{ treeCount }})</button>
        </div>
        <span v-if="mode === 'turn' && files.length" class="changes-summary">
          {{ t("sessionChanges.files", { count: files.length }, files.length) }}
          <span class="changes-stat" data-tone="success">+{{ totals.added }}</span>
          <span class="changes-stat" data-tone="danger">−{{ totals.removed }}</span>
        </span>
        <span v-else-if="mode === 'tree'" class="changes-summary">
          {{ t("sessionChanges.workingTree") }}
          <span v-if="treeCount > 0" class="ui-badge" data-size="sm">{{ treeCount }}</span>
        </span>
        <div v-if="reviewTotal > 0" class="ui-progress changes-review-progress" data-size="md" :data-complete="reviewDone === reviewTotal ? '' : undefined" role="progressbar" :aria-label="t('sessionChanges.reviewProgress')" aria-valuemin="0" :aria-valuemax="reviewTotal" :aria-valuenow="reviewDone">
          <span :style="{ '--value': `${reviewPercent}%` }" />
        </div>
        <span v-if="reviewTotal > 0" class="ui-badge changes-reviewed-progress" data-size="sm" :data-tone="reviewDone === reviewTotal ? 'success' : undefined">{{ t("sessionChanges.reviewedCount", { done: reviewDone, total: reviewTotal }) }}</span>
        <button type="button" class="ui-icon-button changes-copy-all" data-variant="ghost" data-size="sm" :disabled="!canCopyAllPatch || copyingAllPatch" :aria-busy="copyingAllPatch" :aria-label="t('sessionChanges.copyAllPatch')" v-tooltip="t('sessionChanges.copyAllPatch')" @click="copyAllPatch">
          <Copy aria-hidden="true" />
        </button>
        <div ref="shortcutsWrap" class="changes-shortcuts-wrap">
          <button type="button" class="ui-icon-button changes-shortcuts" data-variant="ghost" data-size="xs" :aria-expanded="shortcutsOpen" :aria-label="t('diff.legendTitle')" v-tooltip="t('diff.legendTitle')" @click="toggleShortcutLegend">
            <Keyboard aria-hidden="true" />
          </button>
          <div v-if="shortcutsOpen" class="ui-popover changes-shortcuts-popover" role="dialog" :aria-label="t('diff.legendTitle')">
            <div class="changes-legend-head">
              <strong>{{ t("diff.legendTitle") }}</strong>
              <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="shortcutsOpen = false"><X aria-hidden="true" /></button>
            </div>
            <dl class="changes-legend-list">
              <div><dt><kbd class="ui-kbd">j</kbd><kbd class="ui-kbd">k</kbd></dt><dd>{{ t("diff.legendFiles") }}</dd></div>
              <div><dt><kbd class="ui-kbd">]</kbd><kbd class="ui-kbd">[</kbd></dt><dd>{{ t("diff.legendHunks") }}</dd></div>
              <div v-if="mode === 'tree'"><dt><kbd class="ui-kbd">s</kbd><kbd class="ui-kbd">u</kbd></dt><dd>{{ t("diff.legendStage") }}</dd></div>
              <div><dt><kbd class="ui-kbd">v</kbd></dt><dd>{{ t("diff.legendReview") }}</dd></div>
              <div><dt><kbd class="ui-kbd">d</kbd></dt><dd>{{ t("diff.legendMode") }}</dd></div>
              <div><dt><kbd class="ui-kbd">w</kbd></dt><dd>{{ t("diff.legendWrap") }}</dd></div>
              <div><dt><kbd class="ui-kbd">c</kbd></dt><dd>{{ t("diff.legendChangesOnly") }}</dd></div>
              <div><dt><kbd class="ui-kbd">o</kbd></dt><dd>{{ t("diff.legendOpen") }}</dd></div>
              <div><dt><kbd class="ui-kbd">↵</kbd></dt><dd>{{ t("diff.legendToggle") }}</dd></div>
            </dl>
          </div>
        </div>
        <button v-if="mode === 'tree'" type="button" class="ui-icon-button changes-refresh" data-variant="ghost" data-size="sm" :disabled="treeLoading" :aria-label="t('git.refresh')" v-tooltip="t('git.refresh')" @click="loadTree()">
          <RefreshCw :class="{ 'is-spinning': treeLoading }" aria-hidden="true" />
        </button>
      </div>
      <div v-if="filterVisible || reviewTotal > 0 || quickFiltersVisible || (mode === 'tree' && reviewedUnstagedPaths.length > 0) || (mode === 'turn' ? visibleFiles.length > 0 : visibleTreeRows.length > 0)" class="changes-header-secondary">
        <div v-if="quickFiltersVisible" class="changes-quick-filters" role="group" :aria-label="t('sessionChanges.quickFilters')">
          <button v-for="option in quickFilterOptions" :key="option.value" type="button" class="ui-chip" :aria-pressed="quickFilter === option.value" @click="quickFilter = option.value">{{ option.label }}</button>
        </div>
        <div v-if="filterVisible" class="changes-filter">
          <div class="ui-field-wrap">
            <Search :size="14" aria-hidden="true" />
            <input v-model="fileFilter" class="ui-field changes-filter-input" data-size="xs" type="search" :placeholder="t('sessionChanges.filterPlaceholder')" :aria-label="t('sessionChanges.filter')" @keydown="onFilterKeydown">
          </div>
          <button v-if="fileFilter !== ''" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.clearFilter')" v-tooltip="t('sidebar.clearFilter')" @click="clearFileFilter">
            <X aria-hidden="true" />
          </button>
        </div>
        <button v-if="reviewTotal > 0" type="button" class="ui-button changes-review-action" data-variant="ghost" data-size="xs" :aria-pressed="hideReviewed" @click="hideReviewed = !hideReviewed">{{ t("sessionChanges.hideReviewed") }}</button>
        <button v-if="reviewTotal > 0 && reviewDone < reviewTotal" type="button" class="ui-button changes-review-action" data-variant="ghost" data-size="xs" @click="jumpNextUnreviewed()">{{ t("sessionChanges.nextUnreviewed") }}</button>
        <button v-if="mode === 'tree' && reviewedUnstagedPaths.length > 0" type="button" class="ui-button changes-stage-reviewed" data-variant="primary" data-size="xs" :disabled="pending !== undefined || connection.phase !== 'connected'" @click="stageReviewed">{{ t("sessionChanges.stageReviewed", { count: reviewedUnstagedPaths.length }) }}</button>
        <button v-if="mode === 'turn' && visibleFiles.length" type="button" class="ui-button changes-collapse-all" data-variant="ghost" data-size="xs" @click="toggleAllFold">{{ allFolded ? t("sessionChanges.expandAll") : t("sessionChanges.collapseAll") }}</button>
        <button v-else-if="mode === 'tree' && visibleTreeRows.length" type="button" class="ui-button changes-collapse-all" data-variant="ghost" data-size="xs" @click="toggleAllTree">{{ allTreeOpen ? t("sessionChanges.collapseAll") : t("sessionChanges.expandAll") }}</button>
      </div>
    </header>

    <div ref="body" class="changes-body app-scroll-viewport">
      <template v-if="mode === 'turn'">
        <div v-if="!view || view.status === 'loading' || view.loadingOlder" class="ui-skeleton-stack" role="status" :aria-label="t('common.loading')">
          <span class="ui-skeleton ui-skeleton-line" style="width: 55%" />
          <span class="ui-skeleton ui-skeleton-line" style="width: 88%" />
          <span class="ui-skeleton ui-skeleton-line" style="width: 72%" />
        </div>
        <div v-else-if="view.hasOlder && view.olderError" class="changes-empty" role="alert">
          <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="chat.loadOlder(sessionId, 1)">{{ t("timeline.olderFailed") }}</button>
        </div>
        <p v-else-if="files.length === 0" class="changes-empty">{{ t("sessionChanges.empty") }}</p>
        <div v-else-if="visibleFiles.length === 0 && hideReviewed && reviewDone === reviewTotal" class="changes-empty changes-all-reviewed">
          <span>{{ t("sessionChanges.allReviewed") }}</span>
          <button type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="resetReviewed">{{ t("sessionChanges.resetReviewed") }}</button>
        </div>
        <p v-else-if="visibleFiles.length === 0" class="changes-empty">{{ t("sessionChanges.noMatches") }}</p>
        <section v-for="file in visibleFiles" :key="file.path" class="changes-file" :data-path="file.path" :data-active="activeChangeKey === turnKey(file.path) ? '' : undefined">
          <div class="changes-file-head">
            <button type="button" class="changes-file-toggle" :aria-expanded="!isTurnFolded(file.path)" :title="file.path" @click="toggleTurnFold(file)" @contextmenu.prevent="fileMenu?.open($event, { path: file.path, label: workspacePath(file.path, cwd), dir: false })">
              <ChevronRight :size="14" :class="{ 'is-expanded': !isTurnFolded(file.path) }" aria-hidden="true" />
              <span class="changes-file-path">{{ workspacePath(file.path, cwd) }}</span>
              <span class="changes-stat" data-tone="success">+{{ file.added }}</span>
              <span v-if="file.removed" class="changes-stat" data-tone="danger">−{{ file.removed }}</span>
            </button>
            <button type="button" class="ui-icon-button changes-file-copy" data-variant="ghost" data-size="xs" :aria-label="t('sessionChanges.copyDiff')" v-tooltip="t('sessionChanges.copyDiff')" @click="copyTurnDiff(file)">
              <Copy aria-hidden="true" />
            </button>
            <button type="button" class="ui-icon-button changes-file-copy" data-variant="ghost" data-size="xs" :aria-label="t('diff.askFileReview')" v-tooltip="t('diff.askFileReview')" @click="askAiReviewTurn(file)">
              <Sparkles aria-hidden="true" />
            </button>
            <label class="ui-choice changes-reviewed" v-tooltip="t('sessionChanges.reviewed')">
              <input class="ui-check" type="checkbox" :checked="isTurnReviewed(file.path)" :aria-label="t('sessionChanges.reviewed')" @change="toggleTurnReviewed(file, ($event.target as HTMLInputElement).checked)">
              <span>{{ t("sessionChanges.reviewed") }}</span>
            </label>
            <button type="button" class="ui-icon-button changes-file-open" data-variant="ghost" data-size="xs" :aria-label="t('sessionChanges.openInFiles')" v-tooltip="t('sessionChanges.openInFiles')" @click="openInFiles(file.path)">
              <FileCode aria-hidden="true" />
            </button>
          </div>
          <div v-if="!isTurnFolded(file.path)" class="changes-file-body">
            <template v-for="(edit, index) in file.edits" :key="edit.key">
              <hr v-if="index > 0" class="changes-separator">
              <DiffLines :ref="(el) => trackDiffRef(`${turnKey(file.path)}:${edit.key}`, el)" :lines="edit.lines" :lang="fileLanguage(file.path)" numbered pickable jumpable view-switch :marked="marked(edit)" @pick="pickEdit(file.path, edit, $event)" @jump="openInFiles(file.path, undefined, $event)">
                <template #after="{ index: line }">
                  <form v-if="drafting?.key === noteKey(edit, line)" class="review-draft" @submit.prevent="saveNote">
                    <textarea ref="draftField" v-model="draftText" class="ui-field" rows="2" :placeholder="t('review.placeholder')" :aria-label="t('review.placeholder')" @keydown="onNoteKeydown" />
                    <div class="review-draft-actions">
                      <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="drafting = undefined">{{ t("common.cancel") }}</button>
                      <button type="submit" class="ui-button" data-variant="secondary" data-size="sm">{{ t("review.save") }}</button>
                    </div>
                  </form>
                  <p v-else-if="noteByKey(noteKey(edit, line))" class="review-note">
                    <MessageSquare :size="12" aria-hidden="true" />
                    <span>{{ noteByKey(noteKey(edit, line))!.note }}</span>
                    <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('review.remove')" v-tooltip="t('review.remove')" @click="ui.removeReviewNote(sessionId, noteKey(edit, line))"><Trash2 aria-hidden="true" /></button>
                  </p>
                </template>
              </DiffLines>
              <p v-if="edit.hidden" class="changes-hidden">{{ t("sessionChanges.hiddenLines", { count: edit.hidden }, edit.hidden) }}</p>
            </template>
          </div>
        </section>
      </template>
      <template v-else>
        <p v-if="treeError" class="ui-banner" data-tone="danger" role="alert">{{ treeError }}</p>
        <div v-if="!tree && !treeError && treeLoading" class="changes-empty" role="status">{{ t("common.loading") }}</div>
        <div v-else-if="!tree && !treeError" class="changes-empty" role="status">{{ connection.phase !== 'connected' ? t("page.reconnecting") : t("sessionChanges.empty") }}</div>
        <template v-else-if="tree">
          <p v-if="tree.truncated" class="ui-banner" data-tone="warning">{{ t("git.truncated") }}</p>
          <p v-if="treeGroups.length === 0" class="changes-empty">{{ t("git.clean") }}</p>
          <div v-else-if="visibleTreeGroups.length === 0 && hideReviewed && reviewDone === reviewTotal" class="changes-empty changes-all-reviewed">
            <span>{{ t("sessionChanges.allReviewed") }}</span>
            <button type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="resetReviewed">{{ t("sessionChanges.resetReviewed") }}</button>
          </div>
          <p v-else-if="visibleTreeGroups.length === 0" class="changes-empty">{{ t("sessionChanges.noMatches") }}</p>
          <section v-for="group in visibleTreeGroups" :key="group.key" class="changes-group">
            <header class="changes-group-header">
              <span class="changes-group-title">{{ group.title }}<span class="ui-badge" data-size="sm">{{ group.files.length }}</span></span>
              <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="pending !== undefined || connection.phase !== 'connected'" v-tooltip="treeFiltered ? `${group.action === 'stage' ? t('git.stageAll') : t('git.unstageAll')} (${group.files.length})` : undefined" @click="groupAction(group)">{{ group.action === "stage" ? t("git.stageAll") : t("git.unstageAll") }}<template v-if="treeFiltered"> ({{ group.files.length }})</template></button>
            </header>
            <div v-for="row in group.files" :key="row.key" class="changes-tree-file" :data-tree-key="row.key" :data-active="activeChangeKey === treeKey(row.key) ? '' : undefined">
              <div class="changes-tree-row">
                <button type="button" class="changes-tree-toggle" :aria-expanded="row.open" :title="row.file.path" @click="toggleTreeRow(group.staged, row)">
                  <ChevronRight :size="14" :class="{ 'is-expanded': row.open }" aria-hidden="true" />
                  <span class="ui-badge changes-status" data-size="sm" :data-tone="statusTone(row.file.status)">{{ statusLabel(row.file.status) }}</span>
                  <span class="changes-file-path">{{ fileLabel(row.file) }}</span>
                  <span v-if="row.file.binary" class="changes-stat">{{ t("git.binary") }}</span>
                  <template v-else>
                    <span v-if="row.file.added !== undefined" class="changes-stat" data-tone="success">+{{ row.file.added }}</span>
                    <span v-if="row.file.removed !== undefined" class="changes-stat" data-tone="danger">−{{ row.file.removed }}</span>
                  </template>
                </button>
                <div class="changes-tree-actions">
                  <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('diff.askFileReview')" v-tooltip="t('diff.askFileReview')" @click="askAiReviewTree(row, group.staged)">
                    <Sparkles aria-hidden="true" />
                  </button>
                  <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('sessionChanges.copyDiff')" v-tooltip="t('sessionChanges.copyDiff')" @click="copyTreeDiff(row, group.staged)">
                    <Copy aria-hidden="true" />
                  </button>
                  <label class="ui-choice changes-reviewed" v-tooltip="t('sessionChanges.reviewed')">
                    <input class="ui-check" type="checkbox" :checked="isTreeReviewed(row.key)" :aria-label="t('sessionChanges.reviewed')" @change="toggleTreeReviewed(row, ($event.target as HTMLInputElement).checked)">
                    <span>{{ t("sessionChanges.reviewed") }}</span>
                  </label>
                  <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('sessionChanges.openInFiles')" v-tooltip="t('sessionChanges.openInFiles')" @click="openInFiles(row.file.path, tree?.root)">
                    <FileCode aria-hidden="true" />
                  </button>
                  <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="pending !== undefined || connection.phase !== 'connected'" :aria-label="group.action === 'stage' ? t('git.stage') : t('git.unstage')" v-tooltip="group.action === 'stage' ? t('git.stage') : t('git.unstage')" @click="group.action === 'stage' ? stageFile(row.file) : unstageFile(row.file)">
                    <Plus v-if="group.action === 'stage'" aria-hidden="true" /><Minus v-else aria-hidden="true" />
                  </button>
                </div>
              </div>
              <div v-if="row.open" class="changes-tree-diff">
                <template v-if="row.diff?.status === 'failed'">
                  <p class="changes-tree-note" role="alert">{{ row.diff?.error }}</p>
                </template>
                <template v-else-if="row.diff?.status === 'loaded'">
                  <template v-if="row.diff?.diff?.binary">
                    <p class="changes-tree-note">{{ t("git.binaryFile") }}</p>
                  </template>
                  <template v-else>
                    <DiffLines
                      v-if="(row.diff?.lines?.length ?? 0) > 0"
                      :ref="(el) => trackDiffRef(treeKey(row.key), el)"
                      :lines="row.diff?.lines ?? []"
                      :lang="fileLanguage(row.file.path)"
                      numbered
                      pickable
                      jumpable
                      view-switch
                      :marked="treeMarked(row.key, row.diff?.lines ?? [])"
                      :hunk-actions="hunkActionsFor(group, row)"
                      :hunk-busy="pending !== undefined || connection.phase !== 'connected'"
                      askable
                      @pick="pickTree(row, $event)"
                      @jump="openInFiles(row.file.path, tree?.root, $event)"
                      @stage-hunk="applyHunk(row, 'stage', $event)"
                      @unstage-hunk="applyHunk(row, 'unstage', $event)"
                      @discard-hunk="discardHunk(row, $event)"
                      @ask-hunk="askAiHunk(row, $event)"
                    >
                      <template #after="{ index: line }">
                        <form v-if="drafting?.key === treeNoteKey(row.key, line)" class="review-draft" @submit.prevent="saveNote">
                          <textarea ref="draftField" v-model="draftText" class="ui-field" rows="2" :placeholder="t('review.placeholder')" :aria-label="t('review.placeholder')" @keydown="onNoteKeydown" />
                          <div class="review-draft-actions">
                            <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="drafting = undefined">{{ t("common.cancel") }}</button>
                            <button type="submit" class="ui-button" data-variant="secondary" data-size="sm">{{ t("review.save") }}</button>
                          </div>
                        </form>
                        <p v-else-if="noteByKey(treeNoteKey(row.key, line))" class="review-note">
                          <MessageSquare :size="12" aria-hidden="true" />
                          <span>{{ noteByKey(treeNoteKey(row.key, line))!.note }}</span>
                          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('review.remove')" v-tooltip="t('review.remove')" @click="ui.removeReviewNote(sessionId, treeNoteKey(row.key, line))"><Trash2 aria-hidden="true" /></button>
                        </p>
                      </template>
                    </DiffLines>
                    <p v-else class="changes-tree-note">{{ t("git.noDiff") }}</p>
                  </template>
                  <p v-if="row.diff?.diff?.truncated" class="changes-tree-note">{{ t("git.diffTruncated") }}</p>
                </template>
                <p v-else class="changes-tree-note" role="status">{{ t("common.loading") }}</p>
              </div>
            </div>
          </section>
        </template>
      </template>
    </div>
    <ConfirmDialog ref="confirm" />
    <FileContextMenu ref="fileMenu" :session-id="sessionId" />
    <footer v-if="notes.length" class="review-bar">
      <span>{{ t("review.count", { count: notes.length }, notes.length) }}</span>
      <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="ui.clearReviewNotes(sessionId)">{{ t("review.clear") }}</button>
      <button type="button" class="ui-button" data-variant="primary" data-size="sm" @click="putIntoComposer">{{ t("review.insert") }}</button>
    </footer>
  </div>
</template>

<style scoped>
.changes-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; background: var(--background); container-type: inline-size; }
.changes-panel:focus-visible { outline: none; box-shadow: inset 0 0 0 2px color-mix(in oklab, var(--primary) 55%, transparent); }
.changes-header { display: grid; min-width: 0; flex: none; gap: var(--space-1) var(--space-2); padding: var(--space-2) var(--space-3); border-bottom: 1px solid var(--border); font-size: var(--text-sm); }
.changes-header-main, .changes-header-secondary { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); }
.changes-summary { display: flex; min-width: 0; flex: 1 1 auto; align-items: center; gap: var(--space-1); overflow: hidden; color: var(--muted-foreground); white-space: nowrap; }
.changes-filter { display: flex; min-width: 0; max-width: none; flex: 1 1 140px; align-items: center; gap: 2px; }
.changes-filter .ui-field-wrap { min-width: 0; flex: 1; }
.changes-filter-input { height: var(--control-xs); font-size: var(--text-xs); }
.changes-mode { margin-left: 0; flex: none; }
.changes-reviewed-progress { flex: none; }
.changes-review-progress { width: clamp(72px, 18%, 140px); flex: 1 1 96px; max-width: 160px; }
.changes-review-progress[data-complete] > span { border-radius: var(--radius-pill); background: var(--success); }
.changes-quick-filters { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
.changes-copy-all, .changes-shortcuts, .changes-stage-reviewed { flex: none; }
.changes-shortcuts-wrap { position: relative; flex: none; }
.changes-shortcuts-popover { position: absolute; top: calc(100% + 4px); right: 0; width: 256px; padding: var(--space-2) var(--space-3); }
.changes-legend-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: var(--space-2); font-size: var(--text-xs); }
.changes-legend-list { display: grid; gap: 6px; margin: 0; font-size: var(--text-xs); }
.changes-legend-list > div { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); }
.changes-legend-list dt { display: inline-flex; flex: none; gap: 3px; }
.changes-legend-list dd { margin: 0; color: var(--muted-foreground); text-align: right; }
.changes-refresh { flex: none; }
.changes-collapse-all { margin-left: auto; flex: none; }
.changes-review-action[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.changes-all-reviewed { display: grid; justify-items: center; gap: var(--space-2); }
.changes-body { display: flex; min-height: 0; flex: 1; flex-direction: column; gap: var(--space-2); padding: var(--space-3); overflow-y: auto; }
.changes-body { padding-top: var(--space-3); }
.changes-empty { margin: auto; color: var(--muted-foreground); font-size: var(--text-sm); }
.changes-file { flex: none; overflow: hidden; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); transition: border-color var(--duration-hover) ease, box-shadow var(--duration-hover) ease; }
.changes-file[data-active], .changes-tree-file[data-active] { border-color: color-mix(in oklab, var(--primary) 55%, var(--border)); box-shadow: 0 0 0 2px color-mix(in oklab, var(--primary) 26%, transparent); }
.changes-file-head { display: flex; min-width: 0; align-items: center; background: var(--muted); }
.changes-file-toggle { display: flex; min-width: 0; height: var(--control-md); flex: 1; align-items: center; gap: var(--space-2); padding: 0 var(--space-2); border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.changes-file-toggle:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.changes-file-toggle > svg { flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.changes-file-toggle > svg.is-expanded { transform: rotate(90deg); }
.changes-file-open { margin-right: var(--space-1); }
.changes-reviewed { flex: none; gap: var(--space-1); padding: 0 var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.changes-file-path { min-width: 0; flex: 1; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.changes-stat { flex: none; font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.changes-stat[data-tone="success"] { color: var(--success); }
.changes-stat[data-tone="danger"] { color: var(--danger); }
.changes-file-body { border-top: 1px solid var(--border); overflow-x: auto; animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.changes-separator { margin: 0; border: 0; border-top: 1px dashed var(--border); }
.changes-hidden { margin: 0; padding: 0 var(--space-3) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.review-draft { display: grid; gap: var(--space-2); margin: var(--space-1) var(--space-3) var(--space-2); font-family: var(--font-sans); }
.review-draft > .ui-field { width: 100%; resize: vertical; }
.review-draft-actions { display: flex; justify-content: flex-end; gap: var(--space-1); }
.review-note { display: flex; align-items: flex-start; gap: var(--space-2); margin: var(--space-1) var(--space-3) var(--space-2); padding: var(--space-1) var(--space-2); border-radius: var(--control-sm-radius); background: color-mix(in oklab, var(--warning) 12%, transparent); font: var(--text-sm)/var(--leading-relaxed) var(--font-sans); white-space: pre-wrap; }
.review-note > svg { flex: none; margin-top: 4px; color: var(--warning); }
.review-note > span { min-width: 0; flex: 1; overflow-wrap: anywhere; }
.review-bar { display: flex; flex: none; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-3); border-top: 1px solid var(--border); font-size: var(--text-sm); }
.review-bar > span { margin-right: auto; color: var(--muted-foreground); }
.changes-group { display: grid; min-width: 0; flex: none; gap: var(--space-1); }
.changes-group-header { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.changes-group-title { display: inline-flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.changes-tree-file { min-width: 0; overflow: hidden; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); transition: border-color var(--duration-hover) ease, box-shadow var(--duration-hover) ease; }
.changes-tree-row { display: flex; min-width: 0; align-items: center; }
.changes-tree-toggle { display: flex; min-width: 0; min-height: var(--control-md); flex: 1; align-items: center; gap: var(--space-1); padding: var(--space-1) var(--space-2); border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.changes-tree-toggle:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.changes-tree-toggle > svg { flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.changes-tree-toggle > svg.is-expanded { transform: rotate(90deg); }
.changes-status { min-width: 18px; padding: 0 4px; font-family: var(--font-mono); }
.changes-tree-actions { display: flex; flex: none; align-items: center; gap: 1px; padding-right: var(--space-1); }
.changes-tree-actions .changes-reviewed { margin-right: var(--space-1); }
.changes-tree-diff { border-top: 1px solid var(--border); overflow-x: auto; animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.changes-tree-note { margin: 0; padding: var(--space-2) var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
@container (max-width: 420px) {
  .changes-filter { max-width: none; flex: 1 1 100%; }
  .changes-header-secondary .changes-collapse-all { margin-left: 0; }
  .changes-reviewed > span { display: none; }
}
@media (prefers-reduced-motion: reduce) {
  .changes-review-progress > span, .changes-file, .changes-tree-file, .changes-file-toggle > svg, .changes-tree-toggle > svg { transition: none; }
  .changes-file-body, .changes-tree-diff { animation: none; }
}
</style>
