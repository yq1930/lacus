<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { Check, ChevronRight, CircleCheck, CircleDashed, CircleMinus, CircleX, Copy, ExternalLink, FileCode, FileDiff, GitCommit, GitFork, GitPullRequest, History, Keyboard, LoaderCircle, MessageSquare, MessageSquarePlus, Minus, Plus, RefreshCw, RotateCcw, Search, Sparkles, Trash2, Wrench, X } from "lucide-vue-next"
import { shortcutContext } from "../../../app/shortcuts"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
import DiffLines from "../../../components/DiffLines.vue"
import { sendCommandToTerminal } from "../../../components/markdown-code"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { fileLink } from "../../../mentions"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { parseGitDiff, parseMultiFileGitDiff, type GitChangedFile, type GitChanges, type GitCheckState, type GitCommitEntry, type GitCommitFileDiff, type GitCommitShow, type GitDiff, type GitPullRequestView, type GitStatus } from "../../../rpc/git"
import type { DiffLine } from "../../session/transcript/tool-display"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { useSessionsStore } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { usePanesStore } from "../../../stores/panes"
import { useTerminalsStore } from "../../../stores/terminals"
import { useUiStore, type ReviewNote } from "../../../stores/ui"
import { notePullRequest } from "../../../app/auto-archive"
import { autoFixOn, failedChecks, setAutoFix, useCiFix } from "../../../app/auto-fix"
import { useComposerDrafts } from "../../session/composer/composer-drafts"
import { fileLanguage } from "../files/file-language"
import { runStageBatched } from "./stage-batch"
import { useDiffListKeyboard } from "../changes/useDiffListKeyboard"

/**
 * The detail panel's Git view of a Session's directory: its branch and how
 * it stands against its upstream, the branch's pull request with its review
 * and checks, and, for a worktree the Web workspace made, its removal.
 */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const router = useRouter()
const chat = useChatStore()
const connection = useConnectionStore()
const files = useFilesStore()
const git = useGitStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const panes = usePanesStore()
const drafts = useComposerDrafts()
const terminals = useTerminalsStore()
const shown = useSecretMask()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const status = ref<GitStatus>()
const pullRequest = ref<GitPullRequestView>()
const error = ref("")
const loading = ref(false)
const removing = ref(false)
type DiffState = { status: "loading" | "loaded" | "failed"; diff?: GitDiff; lines?: DiffLine[]; error?: string }
type CommitDiffState = { status: "loading" | "loaded" | "failed"; show?: GitCommitShow; files?: GitCommitFileDiff[]; error?: string }
type TreeRow = { file: GitChangedFile; key: string; open: boolean; diff?: DiffState }
type TreeGroup = { key: "staged" | "unstaged" | "untracked"; title: string; staged: boolean; action: "stage" | "unstage"; files: TreeRow[] }
const workingTree = ref<GitChanges>()
const workingTreeError = ref("")
const treeFilter = ref("")
const treeFilterQuery = computed(() => treeFilter.value.trim().toLowerCase())
const syncing = ref<"push" | "pull" | undefined>()
const fallbackCommitDraft = ref("")
const commitMessage = computed<string>({
  get() {
    const directory = cwd.value
    if (directory === undefined) return fallbackCommitDraft.value
    return drafts.keep(`git:${normalizeDirectory(directory)}:commit`, () => ({ text: "" })).text
  },
  set(value: string) {
    const directory = cwd.value
    if (directory === undefined) {
      fallbackCommitDraft.value = value
      return
    }
    drafts.keep(`git:${normalizeDirectory(directory)}:commit`, () => ({ text: "" })).text = value
  },
})
const commitInput = ref<HTMLTextAreaElement>()
const gitTreeSection = ref<HTMLElement>()
const shortcutsWrap = ref<HTMLElement>()
const activeGitRowKey = ref<string>()
const shortcutsOpen = ref(false)
const reviewingTree = ref(false)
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
const commitKeys = shortcutContext().mac ? "⌘↵" : "Ctrl+↵"
const gitDiffRefs = new Map<string, InstanceType<typeof DiffLines>>()
function trackGitDiffRef(key: string, instance: unknown): void {
  if (instance === null || instance === undefined) gitDiffRefs.delete(key)
  else gitDiffRefs.set(key, instance as InstanceType<typeof DiffLines>)
}
const flatVisibleTreeRows = computed(() => visibleTreeGroups.value.flatMap((group) => group.files.map((row) => ({ group, row }))))
function selectedGitRow(): { group: TreeGroup; row: TreeRow } | undefined {
  const list = flatVisibleTreeRows.value
  if (list.length === 0) return undefined
  return (activeGitRowKey.value === undefined ? undefined : list.find((item) => item.row.key === activeGitRowKey.value)) ?? list[0]
}
function moveActiveGitRow(step: 1 | -1): void {
  const list = flatVisibleTreeRows.value
  if (list.length === 0) return
  const current = list.findIndex((item) => item.row.key === activeGitRowKey.value)
  const next = current === -1 ? list[step === 1 ? 0 : list.length - 1]! : list[(current + step + list.length) % list.length]!
  activeGitRowKey.value = next.row.key
  void nextTick(() => {
    const escaped = typeof CSS !== "undefined" && typeof CSS.escape === "function" ? CSS.escape(next.row.key) : next.row.key
    gitTreeSection.value?.querySelector<HTMLElement>(`[data-git-row="${escaped}"]`)?.scrollIntoView?.({ block: "nearest" })
  })
}
const onGitTreeKeydown = useDiffListKeyboard({
  root: gitTreeSection,
  disabled: () => drafting.value !== undefined,
  helpOpen: shortcutsOpen,
  onToggleHelp: () => { shortcutsOpen.value = !shortcutsOpen.value },
  onMoveFile: moveActiveGitRow,
  onMoveHunk: (step) => {
    const picked = selectedGitRow()
    if (picked !== undefined) gitDiffRefs.get(picked.row.key)?.goToHunk(step)
  },
  onToggleDiffMode: () => {
    const picked = selectedGitRow()
    if (picked !== undefined) gitDiffRefs.get(picked.row.key)?.toggleMode()
  },
  onToggleWrap: () => {
    const picked = selectedGitRow()
    if (picked !== undefined) gitDiffRefs.get(picked.row.key)?.toggleWrap()
  },
  onToggleChangesOnly: () => {
    const picked = selectedGitRow()
    if (picked !== undefined) gitDiffRefs.get(picked.row.key)?.toggleChangesOnly()
  },
  onStage: () => {
    const picked = selectedGitRow()
    if (picked !== undefined && !picked.group.staged) void stageFile(picked.row.file)
  },
  onUnstage: () => {
    const picked = selectedGitRow()
    if (picked !== undefined && picked.group.staged) void unstageFile(picked.row.file)
  },
  onToggleFold: () => {
    const picked = selectedGitRow()
    if (picked !== undefined) toggleDiff(picked.group.staged, picked.row.file)
  },
  onOpen: () => {
    const picked = selectedGitRow()
    if (picked !== undefined) void openFileAt(picked.row.file.path)
  },
})
const committing = ref(false)
const generatingCommit = ref(false)
const submitting = ref(false)
const pending = ref<string>()
const expanded = ref<Record<string, boolean>>({})
const diffs = ref<Record<string, DiffState>>({})
const COMMIT_PAGE = 15
const historyOpen = ref(false)
const commits = ref<GitCommitEntry[]>()
const commitsError = ref("")
const commitsLoading = ref(false)
const commitLimit = ref(COMMIT_PAGE)
const commitHasMore = ref(true)
const commitFilter = ref("")
const commitFilterComposing = ref(false)
const copiedCommit = ref<string>()
let copiedCommitTimer: ReturnType<typeof setTimeout> | undefined
const filteredCommits = computed(() => {
  const list = commits.value ?? []
  const query = commitFilter.value.trim().toLowerCase()
  if (query === "") return list
  return list.filter((entry) => entry.subject.toLowerCase().includes(query) || entry.author.toLowerCase().includes(query) || entry.hash.toLowerCase().includes(query) || entry.shortHash.toLowerCase().includes(query))
})
const commitExpanded = ref<Record<string, boolean>>({})
const commitDiffs = ref<Record<string, CommitDiffState>>({})
let historyGeneration = 0
let commitRequest = 0
let diffGeneration = 0
let sessionGeneration = 0
let unmounted = false
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)
const view = computed(() => chat.views[props.sessionId])
const running = computed(() => view.value?.sessionRunning === true || view.value?.running === true)
const worktree = computed(() => status.value !== undefined && status.value.root !== status.value.main)
const gitlab = computed(() => pullRequest.value?.provider === "gitlab")
const checks = computed(() => pullRequest.value?.available === true ? pullRequest.value.pullRequest?.checks ?? [] : [])
/** The checks that failed once all of them finished. */
const failed = computed(() => pullRequest.value?.available === true && pullRequest.value.pullRequest ? failedChecks(pullRequest.value.pullRequest) : undefined)
const historyListId = computed(() => `git-recent-commits-${props.sessionId}`)
const treeMode = computed(() => git.changesAvailable && cwd.value !== undefined && git.places[cwd.value]?.root !== undefined)
const treeCount = computed(() => workingTree.value === undefined ? 0 : workingTree.value.staged.length + workingTree.value.unstaged.length + workingTree.value.untracked.length)
const busy = computed(() => pending.value !== undefined || committing.value || generatingCommit.value)
const needsStageAll = computed(() => workingTree.value !== undefined && workingTree.value.staged.length === 0 && (workingTree.value.unstaged.length > 0 || workingTree.value.untracked.length > 0))
const notes = computed(() => ui.reviewNotes[props.sessionId] ?? [])
const drafting = ref<{ key: string; file: string; line: DiffLine }>()
const draftText = ref("")
const draftField = ref<HTMLTextAreaElement[]>()
const treeGroups = computed<TreeGroup[]>(() => {
  const current = workingTree.value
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
const treeFilterVisible = computed(() => treeCount.value >= 4)
const visibleTreeGroups = computed<TreeGroup[]>(() => {
  const query = treeFilterQuery.value
  if (query === "") return treeGroups.value
  return treeGroups.value
    .map((group) => ({
      ...group,
      files: group.files.filter(({ file }) => fileLabel(file).toLowerCase().includes(query) || file.path.toLowerCase().includes(query)),
    }))
    .filter((group) => group.files.length > 0)
})
const { requestFix } = useCiFix()
const tally = computed(() => (["failure", "pending", "success", "skipped"] as const).flatMap((state) => {
  const count = checks.value.filter((check) => check.state === state || (state === "skipped" && check.state === "neutral")).length
  return count === 0 ? [] : [t(`git.checks.${state}`, { count })]
}).join(" · "))
const REFRESH_MS = 60_000
const COMMIT_PREFIXES = ["feat:", "fix:", "refactor:", "docs:", "test:", "chore:"] as const
const CONVENTIONAL_PREFIX = /^(?:feat|fix|refactor|docs|test|chore)(?:\([^)\n]*\))?!?:\s*/i
const commitFirstLineLength = computed(() => {
  const newline = commitMessage.value.indexOf("\n")
  return (newline === -1 ? commitMessage.value : commitMessage.value.slice(0, newline)).length
})
const currentCommitPrefix = computed(() => {
  const match = CONVENTIONAL_PREFIX.exec(commitMessage.value)
  if (match === null) return ""
  const name = /^(feat|fix|refactor|docs|test|chore)/i.exec(match[0])
  return name === null ? "" : `${name[1]!.toLowerCase()}:`
})
function applyCommitPrefix(prefix: string): void {
  const current = commitMessage.value
  const newline = current.indexOf("\n")
  const first = newline === -1 ? current : current.slice(0, newline)
  const rest = newline === -1 ? "" : current.slice(newline)
  const body = CONVENTIONAL_PREFIX.test(first) ? first.replace(CONVENTIONAL_PREFIX, "") : first.replace(/^\s+/, "")
  commitMessage.value = `${prefix}${body === "" ? " " : ` ${body}`}${rest}`
  void nextTick(() => {
    const input = commitInput.value
    if (input === undefined) return
    input.focus()
    const caret = prefix.length + (body === "" ? 1 : body.length + 1)
    input.setSelectionRange?.(caret, caret)
  })
}
let generation = 0
let timer: ReturnType<typeof setInterval> | undefined
let seenChangesDirectory: string | undefined
let seenChangesRevision: number | undefined

function normalizeDirectory(path: string): string {
  return path.replace(/\\/g, "/").replace(/\/+$/, "")
}

function changesRevisionOf(directory: string | undefined): number | undefined {
  return directory === undefined ? undefined : git.changesRevision[normalizeDirectory(directory)] ?? 0
}

function rememberChangesRevision(directory: string): void {
  seenChangesDirectory = directory
  seenChangesRevision = changesRevisionOf(directory)
}

function message(cause: unknown): string {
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

function formatCommitTime(date: string): string {
  const at = new Date(date)
  if (Number.isNaN(at.getTime())) return date
  return at.toLocaleString(locale.value, {
    ...(at.getFullYear() === new Date().getFullYear() ? {} : { year: "numeric" }),
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  })
}

function resetHistory(): void {
  ++historyGeneration
  ++commitRequest
  historyOpen.value = false
  commits.value = undefined
  commitsError.value = ""
  commitsLoading.value = false
  commitExpanded.value = {}
  commitDiffs.value = {}
  commitLimit.value = COMMIT_PAGE
  commitHasMore.value = true
  commitFilter.value = ""
  commitFilterComposing.value = false
  copiedCommit.value = undefined
  clearTimeout(copiedCommitTimer)
}

function applyCommits(found: GitCommitEntry[]): void {
  commits.value = found
  commitsError.value = ""
  const hashes = new Set(found.map((entry) => entry.hash))
  const nextExpanded: Record<string, boolean> = {}
  const nextDiffs: Record<string, CommitDiffState> = {}
  for (const [hash, open] of Object.entries(commitExpanded.value)) {
    if (open !== true || !hashes.has(hash)) continue
    nextExpanded[hash] = true
    const cached = commitDiffs.value[hash]
    if (cached !== undefined) nextDiffs[hash] = cached
  }
  commitExpanded.value = nextExpanded
  commitDiffs.value = nextDiffs
}

async function loadCommits(): Promise<void> {
  const directory = cwd.value
  const limit = commitLimit.value
  if (directory === undefined || !git.logAvailable || connection.phase !== "connected") return
  const request = ++commitRequest
  commitsLoading.value = true
  commitsError.value = ""
  try {
    const found = await git.log(directory, limit)
    if (request !== commitRequest) return
    applyCommits(found)
    commitHasMore.value = found.length >= limit
  } catch (cause) {
    if (request !== commitRequest) return
    commitsError.value = message(cause)
  } finally {
    if (request === commitRequest) commitsLoading.value = false
  }
}

function loadMoreCommits(): void {
  if (commitsLoading.value) return
  commitLimit.value += COMMIT_PAGE
  void loadCommits()
}

function onCommitFilterKeydown(event: KeyboardEvent): void {
  if (event.isComposing || commitFilterComposing.value || event.keyCode === 229 || recentlyComposing()) return
  if (event.key !== "Escape") return
  if (commitFilter.value !== "") {
    event.preventDefault()
    event.stopPropagation()
    commitFilter.value = ""
  }
}

function clearCommitFilter(): void {
  commitFilter.value = ""
}

async function copyCommitPatch(entry: GitCommitEntry): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (directory === undefined) return
  try {
    const found = await git.show(directory, entry.hash)
    if (!stillCurrent(sessionId, directory, token)) return
    await copyText(shown.value(found.diff))
    if (!stillCurrent(sessionId, directory, token)) return
    copiedCommit.value = entry.hash
    clearTimeout(copiedCommitTimer)
    copiedCommitTimer = setTimeout(() => { copiedCommit.value = undefined }, 1500)
    toast.push({ tone: "success", title: t("git.commitPatchCopied"), description: entry.shortHash })
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: message(cause) })
  }
}

async function commitFiles(entry: GitCommitEntry): Promise<string[]> {
  const cached = commitDiffs.value[entry.hash]
  if (cached?.status === "loaded") {
    if (cached.files !== undefined) return cached.files.map((file) => file.path)
    if (cached.show !== undefined) return parseMultiFileGitDiff(cached.show.diff).map((file) => file.path)
  }
  const directory = cwd.value
  if (directory === undefined) return []
  const found = await git.show(directory, entry.hash)
  return parseMultiFileGitDiff(found.diff).map((file) => file.path)
}

async function askAiAboutCommit(entry: GitCommitEntry): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  try {
    const files = await commitFiles(entry)
    if (!stillCurrent(sessionId, directory, token)) return
    ui.requestComposerInsert(sessionId, t("git.askAiCommitPrompt", {
      hash: entry.shortHash,
      subject: entry.subject,
      author: entry.author,
      files: files.length > 0 ? files.join("\n") : t("git.askAiCommitNoFiles"),
    }))
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: message(cause) })
  }
}

function toggleHistory(): void {
  historyOpen.value = !historyOpen.value
  if (historyOpen.value && commits.value === undefined) void loadCommits()
}

function isCommitOpen(hash: string): boolean {
  return commitExpanded.value[hash] === true
}

function toggleCommit(entry: GitCommitEntry): void {
  const open = !isCommitOpen(entry.hash)
  commitExpanded.value = { ...commitExpanded.value, [entry.hash]: open }
  if (!open || (commitDiffs.value[entry.hash] !== undefined && commitDiffs.value[entry.hash]?.status !== "failed")) return
  void loadCommitDiff(entry.hash)
}

async function loadCommitDiff(hash: string): Promise<void> {
  const directory = cwd.value
  if (directory === undefined || !git.logAvailable) return
  const request = historyGeneration
  commitDiffs.value = { ...commitDiffs.value, [hash]: { status: "loading" } }
  try {
    const found = await git.show(directory, hash)
    if (request !== historyGeneration) return
    commitDiffs.value = { ...commitDiffs.value, [hash]: { status: "loaded", show: found, files: parseMultiFileGitDiff(found.diff) } }
  } catch (cause) {
    if (request !== historyGeneration) return
    commitDiffs.value = { ...commitDiffs.value, [hash]: { status: "failed", error: message(cause) } }
  }
}

async function copyCommitHash(hash: string): Promise<void> {
  try {
    await copyText(hash)
    toast.push({ tone: "success", title: t("git.hashCopied") })
  } catch (cause) {
    toast.push({ tone: "danger", title: message(cause) })
  }
}

async function copyBranch(branch: string): Promise<void> {
  try {
    await copyText(branch)
    toast.push({ tone: "success", title: t("git.branchCopied"), description: branch })
  } catch (cause) {
    toast.push({ tone: "danger", title: message(cause) })
  }
}

function applyChanges(found: GitChanges): void {
  const entries = new Map<string, { staged: boolean; path: string }>()
  const add = (staged: boolean, files: readonly GitChangedFile[]): void => {
    for (const file of files) entries.set(diffKey(staged, file.path), { staged, path: file.path })
  }
  add(true, found.staged)
  add(false, found.unstaged)
  add(false, found.untracked)
  workingTree.value = found
  workingTreeError.value = ""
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
  for (const entry of reload) void loadDiff(diffKey(entry.staged, entry.path), entry.staged, entry.path)
}

let prGeneration = 0

async function refreshPullRequest(directory: string): Promise<void> {
  const request = ++prGeneration
  try {
    const pr = await git.pullRequest(directory)
    if (request !== prGeneration || cwd.value !== directory) return
    pullRequest.value = pr
    if (pr.available) notePullRequest(directory, pr.pullRequest)
  } catch (cause) {
    if (request !== prGeneration || cwd.value !== directory || connection.phase !== "connected") return
    if (pullRequest.value === undefined) {
      pullRequest.value = { provider: "github", available: false, reason: "failed", message: message(cause) }
    }
  }
}

async function refresh(): Promise<void> {
  const request = ++generation
  const directory = cwd.value
  if (directory === undefined || connection.phase !== "connected") {
    loading.value = false
    return
  }
  loading.value = true
  rememberChangesRevision(directory)
  void refreshPullRequest(directory)
  const wantChanges = treeMode.value
  const changesPromise: Promise<GitChanges | undefined> = wantChanges ? git.changes(directory) : Promise.resolve(undefined)
  const [found, changed] = await Promise.allSettled([git.status(directory), changesPromise])
  if (request !== generation) return
  loading.value = false
  if (found.status === "fulfilled") { status.value = found.value; error.value = "" } else error.value = message(found.reason)
  if (wantChanges) {
    if (changed.status === "fulfilled" && changed.value !== undefined) applyChanges(changed.value)
    else if (changed.status === "rejected") workingTreeError.value = message(changed.reason)
  }
  if (historyOpen.value && git.logAvailable) await loadCommits()
}

async function reloadAfterChange(): Promise<void> {
  const request = ++generation
  const directory = cwd.value
  if (directory === undefined || connection.phase !== "connected") {
    loading.value = false
    return
  }
  loading.value = true
  rememberChangesRevision(directory)
  const wantChanges = treeMode.value
  const changesPromise: Promise<GitChanges | undefined> = wantChanges ? git.changes(directory) : Promise.resolve(undefined)
  const [found, changed] = await Promise.allSettled([git.status(directory), changesPromise])
  if (request !== generation) return
  loading.value = false
  if (found.status === "fulfilled") { status.value = found.value; error.value = "" } else error.value = message(found.reason)
  if (wantChanges) {
    if (changed.status === "fulfilled" && changed.value !== undefined) applyChanges(changed.value)
    else if (changed.status === "rejected") workingTreeError.value = message(changed.reason)
  }
  if (historyOpen.value && git.logAvailable) await loadCommits()
}

async function openFileAt(path: string, line?: number): Promise<void> {
  const sessionId = props.sessionId
  const root = workingTree.value?.root ?? cwd.value
  if (root === undefined) return
  const absolute = path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path) ? path : `${root.replace(/\/+$/, "")}/${path.replace(/^(\.\/)+/, "")}`
  try {
    const opened = await files.open(sessionId, absolute, line === undefined ? undefined : { line }, true)
    if (!opened) {
      if (!unmounted && props.sessionId === sessionId) toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
      return
    }
    if (opened === true && !unmounted && props.sessionId === sessionId) panes.show(sessionId, "files")
  } catch (cause) {
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: message(cause) })
  }
}

function submitCommit(): void {
  if (needsStageAll.value) void stageAllAndCommit()
  else void commit()
}

function onCommitKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey || event.key !== "Enter") return
  event.preventDefault()
  event.stopPropagation()
  submitCommit()
}

async function commit(): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  const text = commitMessage.value.trim()
  if (directory === undefined || busy.value || text === "" || (workingTree.value?.staged.length ?? 0) === 0 || connection.phase !== "connected") return
  committing.value = true
  try {
    const result = await git.commit(directory, text)
    if (!stillCurrent(sessionId, directory, token)) return
    commitMessage.value = ""
    expanded.value = {}
    diffs.value = {}
    ++diffGeneration
    toast.push({ tone: "success", title: `${t("git.committed")} ${result.commit}`, description: result.summary || result.commit })
    await reloadAfterChange()
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t("git.commitFailed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) committing.value = false
  }
}

function pathSummary(files: readonly GitChangedFile[]): string {
  if (files.length === 0) return t("git.aiCommitEmpty")
  const listed = files.slice(0, 20).map(fileLabel)
  if (files.length > listed.length) listed.push(`… +${files.length - listed.length}`)
  return listed.join(", ")
}

function cleanGeneratedCommit(raw: string): string {
  let text = raw.trim()
  const fenced = /^```(?:text|git|commit|markdown)?\s*\n([\s\S]*?)\n```$/i.exec(text)
  if (fenced !== null) text = fenced[1]!.trim()
  if ((text.startsWith("\"") && text.endsWith("\"")) || (text.startsWith("`") && text.endsWith("`"))) {
    text = text.slice(1, -1).trim()
  }
  return text
}

async function askAiToCommit(): Promise<void> {
  const tree = workingTree.value
  if (tree === undefined || generatingCommit.value) return
  const view = chat.views[props.sessionId]
  const directory = cwd.value ?? status.value?.root
  const canAside = view?.status === "ready" && view.methods.includes("session.btw.ask") && connection.phase === "connected"
  if (!canAside) {
    const prompt = t("git.aiCommitPrompt", {
      branch: status.value?.branch ?? t("git.detached"),
      staged: tree.staged.length,
      stagedFiles: pathSummary(tree.staged),
      unstaged: tree.unstaged.length,
      unstagedFiles: pathSummary(tree.unstaged),
      untracked: tree.untracked.length,
      untrackedFiles: pathSummary(tree.untracked),
    })
    ui.requestComposerInsert(props.sessionId, prompt)
    return
  }
  const targetFiles = tree.staged.length > 0 ? tree.staged : tree.unstaged
  const useStaged = tree.staged.length > 0
  if (targetFiles.length === 0 && tree.untracked.length === 0) {
    toast.push({ tone: "info", title: t("git.clean") })
    return
  }
  generatingCommit.value = true
  const sessionId = props.sessionId
  const currentCwd = cwd.value
  const token = sessionGeneration
  try {
    let diffExcerpt = ""
    if (directory !== undefined && targetFiles.length > 0) {
      const sample = targetFiles.filter((file) => !file.binary).slice(0, 4)
      const fetched = await Promise.all(sample.map((file) => git.diff(directory, file.path, useStaged).catch(() => undefined)))
      if (!stillCurrent(sessionId, currentCwd, token)) return
      const blocks = fetched
        .filter((entry): entry is NonNullable<typeof entry> => entry !== undefined && entry.diff.trim() !== "")
        .map((entry) => `# ${entry.path}\n${entry.diff.trim()}`)
      const joined = blocks.join("\n\n")
      diffExcerpt = joined.length > 6000 ? `${joined.slice(0, 6000)}\n…` : joined
    }
    const sidePrompt = t("git.aiCommitAsidePrompt", {
      branch: status.value?.branch ?? t("git.detached"),
      scope: useStaged ? t("git.staged") : t("git.unstaged"),
      files: pathSummary(targetFiles.length > 0 ? targetFiles : tree.untracked),
      diff: diffExcerpt || t("git.aiCommitEmpty"),
    })
    const answer = await chat.askAside(sessionId, sidePrompt)
    if (!stillCurrent(sessionId, currentCwd, token)) return
    const cleaned = cleanGeneratedCommit(answer)
    if (cleaned === "") {
      toast.push({ tone: "info", title: t("git.aiCommitFailed") })
      return
    }
    commitMessage.value = cleaned
    toast.push({ tone: "success", title: t("git.aiCommitGenerated") })
    void nextTick(() => commitInput.value?.focus())
  } catch (cause) {
    if (stillCurrent(sessionId, currentCwd, token)) {
      toast.push({ tone: "danger", title: t("git.aiCommitFailed"), description: message(cause) })
    }
  } finally {
    if (stillCurrent(sessionId, currentCwd, token)) generatingCommit.value = false
  }
}

async function syncUpstream(kind: "push" | "pull"): Promise<void> {
  const sessionId = props.sessionId
  const token = sessionGeneration
  const directory = cwd.value ?? status.value?.root
  if (directory === undefined || connection.phase !== "connected" || syncing.value !== undefined) return
  syncing.value = kind
  try {
    await sendCommandToTerminal(sessionId, directory, kind === "push" ? "git push" : "git pull --rebase", { panes, terminals, toast, t })
  } finally {
    if (!unmounted && sessionGeneration === token && props.sessionId === sessionId) syncing.value = undefined
  }
}

async function stageAllAndCommit(): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  const text = commitMessage.value.trim()
  if (directory === undefined || busy.value || text === "" || connection.phase !== "connected") return
  if ((workingTree.value?.staged.length ?? 0) > 0) {
    await commit()
    return
  }
  committing.value = true
  try {
    await git.stage(directory, { all: true })
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) {
      committing.value = false
      toast.push({ tone: "danger", title: t("git.stageFailed"), description: message(cause) })
    }
    return
  }
  if (!stillCurrent(sessionId, directory, token)) return
  try {
    const result = await git.commit(directory, text)
    if (!stillCurrent(sessionId, directory, token)) return
    commitMessage.value = ""
    expanded.value = {}
    diffs.value = {}
    ++diffGeneration
    toast.push({ tone: "success", title: `${t("git.committed")} ${result.commit}`, description: result.summary || result.commit })
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t("git.commitFailed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) {
      committing.value = false
      await reloadAfterChange()
    }
  }
}

async function runStage(action: "stage" | "unstage", options: { paths?: string[]; all?: boolean }, key: string): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (directory === undefined || busy.value) return
  pending.value = key
  try {
    const apply = (opts: { paths?: string[]; all?: boolean }) => action === "stage" ? git.stage(directory, opts) : git.unstage(directory, opts)
    if (options.paths !== undefined && options.paths.length > 0) {
      await runStageBatched(options.paths, async (batch) => {
        if (!stillCurrent(sessionId, directory, token)) return
        await apply({ paths: batch })
      })
    } else {
      await apply(options)
    }
    if (!stillCurrent(sessionId, directory, token)) return
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t(action === "stage" ? "git.stageFailed" : "git.unstageFailed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) {
      pending.value = undefined
      // A batch that failed partway still changed the index; show what Git now holds either way.
      await reloadAfterChange()
    }
  }
}

function stageFile(file: GitChangedFile): void {
  void runStage("stage", { paths: [file.path] }, `stage:${file.path}`)
}

function unstageFile(file: GitChangedFile): void {
  void runStage("unstage", { paths: [file.path] }, `unstage:${file.path}`)
}

function reloadOpenDiscardedFile(sessionId: string, directory: string, relPath: string): void {
  const openTabs = files.bySession[sessionId]
  if (openTabs === undefined || openTabs.length === 0) return
  const normRel = relPath.replace(/\\/g, "/").replace(/^\/+/, "")
  const normDir = directory.replace(/\\/g, "/").replace(/\/+$/, "")
  const normRoot = (workingTree.value?.root ?? directory).replace(/\\/g, "/").replace(/\/+$/, "")
  const full = `${normRoot}/${normRel}`
  for (const tab of openTabs) {
    const normTab = tab.path.replace(/\\/g, "/")
    if (normTab === full || (normRoot === normDir && normTab === normRel)) {
      void files.reload(sessionId, tab.path)
    }
  }
}

async function discardFile(group: TreeGroup, file: GitChangedFile): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (directory === undefined || busy.value || !git.discardAvailable || connection.phase !== "connected" || file.status === "U") return
  const untracked = group.key === "untracked"
  const prompt = t(untracked ? "git.discardUntrackedConfirm" : "git.discardUnstagedConfirm", { path: file.path })
  if (!await confirm.value?.open(prompt, { confirmLabel: t("git.discard"), variant: "danger" })) return
  if (!stillCurrent(sessionId, directory, token) || busy.value || connection.phase !== "connected") return
  pending.value = `discard:${file.path}`
  try {
    await git.discard(directory, { paths: [file.path], includeUntracked: untracked })
    if (!stillCurrent(sessionId, directory, token)) return
    reloadOpenDiscardedFile(sessionId, directory, file.path)
    toast.push({ tone: "success", title: t("git.discarded"), description: file.path })
    await reloadAfterChange()
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t("git.discardFailed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) pending.value = undefined
  }
}

function groupAction(group: TreeGroup): void {
  const paths = group.files.map((row) => row.file.path)
  if (paths.length === 0) return
  const useAll = group.key === "staged" && treeFilterQuery.value === "" && workingTree.value?.truncated === true
  void runStage(group.action, useAll ? { all: true } : { paths }, `${group.action}:${group.key}`)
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
    diffs.value = { ...diffs.value, [key]: { status: "failed", error: message(cause) } }
  }
}

function toggleDiff(staged: boolean, file: GitChangedFile): void {
  const key = diffKey(staged, file.path)
  const open = expanded.value[key] !== true
  expanded.value = { ...expanded.value, [key]: open }
  if (!open || (diffs.value[key] !== undefined && diffs.value[key]?.status !== "failed")) return
  void loadDiff(key, staged, file.path)
}

const treeRows = computed(() => visibleTreeGroups.value.flatMap((group) => group.files.map((row) => ({ group, row }))))
const allTreeExpanded = computed(() => treeRows.value.length > 0 && treeRows.value.every(({ row }) => row.open))
const DIFF_LOAD_CONCURRENCY = 4

async function loadDiffsLimited(tasks: readonly (() => Promise<void>)[]): Promise<void> {
  let next = 0
  const worker = async (): Promise<void> => {
    while (next < tasks.length) await tasks[next++]!()
  }
  await Promise.all(Array.from({ length: Math.min(DIFF_LOAD_CONCURRENCY, tasks.length) }, () => worker()))
}

function toggleAllTreeDiffs(): void {
  const next = { ...expanded.value }
  if (allTreeExpanded.value) {
    for (const { row } of treeRows.value) next[row.key] = false
    expanded.value = next
    return
  }
  const loads: Array<() => Promise<void>> = []
  for (const { group, row } of treeRows.value) {
    next[row.key] = true
    const state = diffs.value[row.key]
    if (state === undefined || state.status === "failed") {
      loads.push(() => loadDiff(row.key, group.staged, row.file.path))
    }
  }
  expanded.value = next
  if (loads.length > 0) void loadDiffsLimited(loads)
}

async function copyTreeFileDiff(row: TreeRow, staged: boolean): Promise<void> {
  const sessionId = props.sessionId
  const token = sessionGeneration
  const directory = cwd.value
  if (directory === undefined) return
  let diff = diffs.value[row.key]?.status === "loaded" ? diffs.value[row.key]?.diff : undefined
  if (diff === undefined) {
    try {
      diff = await git.diff(directory, row.file.path, staged)
    } catch (cause) {
      if (stillCurrent(sessionId, directory, token)) {
        toast.push({ tone: "danger", title: t("sessionChanges.copyDiffFailed"), description: message(cause) })
      }
      return
    }
    if (!stillCurrent(sessionId, directory, token)) return
  }
  if (diff.diff === "") {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  try {
    await copyText(shown.value(diff.diff))
    if (stillCurrent(sessionId, directory, token)) {
      toast.push({ tone: "success", title: t("sessionChanges.diffCopied") })
    }
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) {
      toast.push({ tone: "danger", title: t("chat.copyFailed"), description: message(cause) })
    }
  }
}

async function copyPrLink(url: string): Promise<void> {
  try {
    await copyText(url)
    toast.push({ tone: "success", title: t("git.prLinkCopied") })
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.copyFailed"), description: message(cause) })
  }
}

function noteKey(rowKey: string, index: number): string {
  return `${rowKey}:${index}`
}

function noteAt(rowKey: string, index: number): ReviewNote | undefined {
  return notes.value.find((note) => note.key === noteKey(rowKey, index))
}

function marked(rowKey: string, lines: readonly DiffLine[]): Set<number> {
  return new Set(lines.flatMap((_, index) => {
    const key = noteKey(rowKey, index)
    return noteAt(rowKey, index) || drafting.value?.key === key ? [index] : []
  }))
}

function pick(rowKey: string, path: string, lines: readonly DiffLine[], index: number): void {
  const line = lines[index]
  if (line === undefined) return
  const key = noteKey(rowKey, index)
  drafting.value = { key, file: path, line }
  draftText.value = notes.value.find((note) => note.key === key)?.note ?? ""
  void nextTick(() => draftField.value?.[0]?.focus())
}

function saveNote(): void {
  const draft = drafting.value
  const note = draftText.value.trim()
  if (draft === undefined) return
  if (note === "") ui.removeReviewNote(props.sessionId, draft.key)
  else {
    ui.addReviewNote(props.sessionId, {
      key: draft.key,
      file: draft.file,
      ...(draft.line.line === undefined ? {} : { line: draft.line.line }),
      removed: draft.line.sign === "-",
      code: draft.line.text,
      note,
    })
  }
  drafting.value = undefined
}

function onNoteKeydown(event: KeyboardEvent): void {
  if (event.key !== "Enter" || event.shiftKey || event.altKey || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  event.preventDefault()
  saveNote()
}

function onNoteEscape(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  event.preventDefault()
  event.stopPropagation()
  drafting.value = undefined
}

function clearTreeFilter(): void {
  treeFilter.value = ""
}

function onTreeFilterKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  event.preventDefault()
  event.stopPropagation()
  clearTreeFilter()
}

/** One message for the composer: each comment with where it is and the line it is on. */
function reviewMessage(): string {
  const items = notes.value.map((note, index) => {
    const place = `${note.file}${note.line === undefined ? "" : `:${note.line}`}${note.removed ? t("review.removedLine") : ""}`
    const snippet = shown.value(note.code.trim())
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

watch(cwd, () => {
  ++prGeneration
  status.value = undefined
  pullRequest.value = undefined
  workingTree.value = undefined
  workingTreeError.value = ""
  pending.value = undefined
  committing.value = false
  generatingCommit.value = false
  reviewingTree.value = false
  shortcutsOpen.value = false
  submitting.value = false
  removing.value = false
  syncing.value = undefined
  treeFilter.value = ""
  drafting.value = undefined
  draftText.value = ""
  expanded.value = {}
  diffs.value = {}
  resetHistory()
  ++diffGeneration
  if (!panelActive) {
    dirtyWhileInactive = true
    return
  }
  void refresh()
}, { immediate: true })
watch(() => props.sessionId, () => {
  ++sessionGeneration
  pending.value = undefined
  committing.value = false
  generatingCommit.value = false
  reviewingTree.value = false
  shortcutsOpen.value = false
  submitting.value = false
  removing.value = false
  syncing.value = undefined
}, { flush: "sync" })
watch(treeFilterVisible, (shown) => { if (!shown) treeFilter.value = "" })
let panelActive = true
let dirtyWhileInactive = false

watch(() => connection.phase, (phase) => {
  if (phase === "connected") {
    if (!panelActive) {
      dirtyWhileInactive = true
      return
    }
    dirtyWhileInactive = false
    void refresh()
  } else {
    ++generation
    ++prGeneration
    ++diffGeneration
    ++historyGeneration
    ++commitRequest
    loading.value = false
    commitsLoading.value = false
    clearLoadingDiffs()
  }
})
watch(treeMode, (available) => {
  if (!available) {
    workingTree.value = undefined
    workingTreeError.value = ""
    expanded.value = {}
    diffs.value = {}
    resetHistory()
    ++diffGeneration
  } else if (connection.phase === "connected") {
    if (!panelActive) {
      dirtyWhileInactive = true
      return
    }
    void refresh()
  }
})
watch(() => git.logAvailable, (available) => {
  if (!available) resetHistory()
})
// A run may commit, push or open the pull request; read again once it ends.
watch(running, (now, before) => {
  if (before && !now) {
    if (!panelActive) {
      dirtyWhileInactive = true
      return
    }
    void refresh()
  }
})
function startTimer(): void {
  if (timer !== undefined) return
  timer = setInterval(() => {
    if (typeof document !== "undefined" && document.visibilityState !== "visible") return
    void refresh()
  }, REFRESH_MS)
}
function stopTimer(): void {
  if (timer === undefined) return
  clearInterval(timer)
  timer = undefined
}
function stillCurrent(sessionId: string, directory: string | undefined, token: number): boolean {
  return !unmounted && token === sessionGeneration && props.sessionId === sessionId && cwd.value === directory
}

const PROMPT_DIFF_LIMIT = 12_000

function mentionFor(path: string): string {
  if (path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path)) return fileLink(`@${path}`, path)
  const root = (workingTree.value?.root ?? cwd.value ?? "").replace(/\/+$/, "")
  return fileLink(`@${path}`, root === "" ? path : `${root}/${path.replace(/^(\.\/)+/, "")}`)
}

function clipPromptDiff(text: string): string {
  return text.length <= PROMPT_DIFF_LIMIT ? text : `${text.slice(0, PROMPT_DIFF_LIMIT)}\n${t("diff.promptTruncated")}`
}

function hunkFilePatch(row: TreeRow, hunk: { header: string; patch: string }): string {
  const oldHeader = row.file.status === "A" || row.file.status === "?" ? "/dev/null" : `a/${row.file.path}`
  const newHeader = row.file.status === "D" ? "/dev/null" : `b/${row.file.path}`
  const body = hunk.patch.endsWith("\n") ? hunk.patch : `${hunk.patch}\n`
  return `--- ${oldHeader}\n+++ ${newHeader}\n${body}`
}

function hunkActionsFor(group: TreeGroup, row: TreeRow): ("stage" | "unstage" | "discard")[] {
  if (!git.applyPatchAvailable || group.key === "untracked" || row.file.status === "?" || row.file.status === "R" || row.file.status === "C" || row.file.status === "U" || row.file.oldPath !== undefined || row.file.binary || row.diff?.diff?.truncated === true) return []
  return group.staged ? ["unstage"] : ["stage", "discard"]
}

function askAiHunk(row: TreeRow, hunk: { header: string; patch: string }): void {
  const patch = clipPromptDiff(shown.value(hunkFilePatch(row, hunk)))
  const fence = diffFenceFor(patch)
  ui.requestComposerInsert(props.sessionId, `${mentionFor(row.file.path)}\n${t("diff.askHunkPrompt")}\n\n${fence}diff\n${patch}\n${fence}`)
}

function diffFenceFor(text: string): string {
  let maxRun = 0
  for (const match of text.matchAll(/`+/g)) {
    if (match[0].length > maxRun) maxRun = match[0].length
  }
  return "`".repeat(Math.max(3, maxRun + 1))
}

async function reviewWorkingTree(): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  const tree = workingTree.value
  if (directory === undefined || tree === undefined || reviewingTree.value || connection.phase !== "connected") return
  const stagedScope = tree.staged.length > 0
  const candidates = (stagedScope ? tree.staged : tree.unstaged).filter((file) => !file.binary).slice(0, 6)
  if (candidates.length === 0) {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  reviewingTree.value = true
  try {
    const settled = await Promise.allSettled(
      candidates.map(async (file) => {
        const key = diffKey(stagedScope, file.path)
        const cached = diffs.value[key]
        const text = cached?.status === "loaded" ? cached.diff?.diff ?? "" : (await git.diff(directory, file.path, stagedScope)).diff
        return { path: file.path, text: text.trim() }
      }),
    )
    if (!stillCurrent(sessionId, directory, token)) return
    const parts: string[] = []
    let included = 0
    let remaining = PROMPT_DIFF_LIMIT
    const truncatedNotice = `\n${t("diff.promptTruncated")}`
    for (const outcome of settled) {
      if (outcome.status !== "fulfilled" || outcome.value.text === "") continue
      const safeText = shown.value(outcome.value.text)
      const sep = parts.length > 0 ? 2 : 0
      const header = `### ${outcome.value.path}\n`
      const fence = diffFenceFor(safeText)
      const wrapperLen = sep + header.length + fence.length + 5 + fence.length + 1
      if (remaining <= wrapperLen) break
      const bodyBudget = remaining - wrapperLen
      let body = safeText
      let truncated = false
      if (body.length > bodyBudget) {
        if (bodyBudget <= truncatedNotice.length) break
        body = `${body.slice(0, bodyBudget - truncatedNotice.length)}${truncatedNotice}`
        truncated = true
      }
      const chunk = `${header}${fence}diff\n${body}\n${fence}`
      parts.push(chunk)
      included++
      remaining -= sep + chunk.length
      if (truncated || remaining <= 0) break
    }
    if (parts.length === 0) {
      const firstRejected = settled.find((o): o is PromiseRejectedResult => o.status === "rejected")
      if (firstRejected !== undefined && settled.every((o) => o.status === "rejected")) {
        toast.push({ tone: "danger", title: message(firstRejected.reason) })
      } else {
        toast.push({ tone: "info", title: t("git.noDiff") })
      }
      return
    }
    const combined = parts.join("\n\n")
    ui.requestComposerInsert(
      sessionId,
      t(stagedScope ? "git.reviewStagedPrompt" : "git.reviewUnstagedPrompt", { count: included, diff: combined }, included),
    )
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) reviewingTree.value = false
  }
}

async function askAiReviewFile(row: TreeRow, staged: boolean): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (directory === undefined) return
  const cached = diffs.value[row.key]
  let text = cached?.status === "loaded" ? cached.diff?.diff ?? "" : ""
  if (text === "") {
    try {
      text = (await git.diff(directory, row.file.path, staged)).diff
    } catch (cause) {
      if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: message(cause) })
      return
    }
    if (!stillCurrent(sessionId, directory, token)) return
  }
  if (text.trim() === "") {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  const clipped = clipPromptDiff(shown.value(text))
  const fence = diffFenceFor(clipped)
  ui.requestComposerInsert(sessionId, `${mentionFor(row.file.path)}\n${t("diff.askFileReviewPrompt")}\n\n${fence}diff\n${clipped}\n${fence}`)
}

async function applyHunk(row: TreeRow, mode: "stage" | "unstage", hunk: { header: string; patch: string }): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (!git.applyPatchAvailable || directory === undefined || busy.value || connection.phase !== "connected") return
  pending.value = `hunk:${mode}:${row.file.path}`
  try {
    await git.applyPatch(directory, row.file.path, hunkFilePatch(row, hunk), mode)
    if (!stillCurrent(sessionId, directory, token)) return
    await reloadAfterChange()
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t(mode === "stage" ? "git.stageFailed" : "git.unstageFailed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) pending.value = undefined
  }
}

async function discardHunk(row: TreeRow, hunk: { header: string; patch: string }): Promise<void> {
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (!git.applyPatchAvailable || directory === undefined || busy.value || connection.phase !== "connected") return
  if (!await confirm.value?.open(t("diff.discardHunkConfirm", { path: row.file.path }), { confirmLabel: t("git.discard"), variant: "danger" })) return
  if (!stillCurrent(sessionId, directory, token) || busy.value || connection.phase !== "connected") return
  pending.value = `hunk:discard:${row.file.path}`
  try {
    await git.applyPatch(directory, row.file.path, hunkFilePatch(row, hunk), "discard")
    if (!stillCurrent(sessionId, directory, token)) return
    reloadOpenDiscardedFile(sessionId, directory, row.file.path)
    toast.push({ tone: "success", title: t("git.discarded"), description: row.file.path })
    await reloadAfterChange()
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t("git.discardFailed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) pending.value = undefined
  }
}
function clearLoadingDiffs(): void {
  let diffsChanged = false
  const nextDiffs: Record<string, DiffState> = {}
  for (const [key, entry] of Object.entries(diffs.value)) {
    if (entry.status === "loading") diffsChanged = true
    else nextDiffs[key] = entry
  }
  if (diffsChanged) diffs.value = nextDiffs
  let commitDiffsChanged = false
  const nextCommitDiffs: Record<string, CommitDiffState> = {}
  for (const [hash, entry] of Object.entries(commitDiffs.value)) {
    if (entry.status === "loading") commitDiffsChanged = true
    else nextCommitDiffs[hash] = entry
  }
  if (commitDiffsChanged) commitDiffs.value = nextCommitDiffs
}

onMounted(startTimer)
onActivated(() => {
  panelActive = true
  startTimer()
  const directory = cwd.value
  if (directory === undefined || connection.phase !== "connected") return
  const currentRevision = changesRevisionOf(directory)
  if (dirtyWhileInactive || seenChangesDirectory !== directory || currentRevision !== seenChangesRevision) {
    dirtyWhileInactive = false
    void refresh()
    return
  }
  const tree = workingTree.value
  if (tree !== undefined) {
    const tasks: Array<() => Promise<void>> = []
    for (const file of tree.staged) {
      const key = diffKey(true, file.path)
      if (expanded.value[key] === true && diffs.value[key] === undefined) tasks.push(() => loadDiff(key, true, file.path))
    }
    for (const file of [...tree.unstaged, ...tree.untracked]) {
      const key = diffKey(false, file.path)
      if (expanded.value[key] === true && diffs.value[key] === undefined) tasks.push(() => loadDiff(key, false, file.path))
    }
    if (tasks.length > 0) void loadDiffsLimited(tasks)
  }
  if (historyOpen.value && git.logAvailable) {
    for (const [hash, open] of Object.entries(commitExpanded.value)) {
      if (open && commitDiffs.value[hash] === undefined) void loadCommitDiff(hash)
    }
  }
})
onDeactivated(() => {
  panelActive = false
  shortcutsOpen.value = false
  stopTimer()
  if (loading.value || commitsLoading.value) dirtyWhileInactive = true
  ++generation
  ++prGeneration
  ++diffGeneration
  ++historyGeneration
  ++commitRequest
  loading.value = false
  commitsLoading.value = false
  clearLoadingDiffs()
  clearTimeout(copiedCommitTimer)
  copiedCommitTimer = undefined
  copiedCommit.value = undefined
})
onBeforeUnmount(() => {
  shortcutsOpen.value = false
  stopTimer()
  clearTimeout(copiedCommitTimer)
  copiedCommitTimer = undefined
  copiedCommit.value = undefined
  unmounted = true
  ++sessionGeneration
  ++generation
  ++prGeneration
  ++diffGeneration
  ++historyGeneration
  ++commitRequest
})

const STATE_ICON: Record<GitCheckState, typeof CircleCheck> = { success: CircleCheck, failure: CircleX, pending: CircleDashed, skipped: CircleMinus, neutral: CircleMinus }

function prTone(state: string, draft: boolean): string | undefined {
  if (draft) return undefined
  return state === "open" ? "primary" : state === "merged" ? "success" : undefined
}

async function copyPath(path: string): Promise<void> {
  try {
    await copyText(path)
    toast.push({ tone: "success", title: t("git.copied") })
  } catch (cause) {
    toast.push({ tone: "danger", title: message(cause) })
  }
}

async function createPullRequest(): Promise<void> {
  if (submitting.value || unmounted || connection.phase !== "connected") return
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  submitting.value = true
  try {
    await chat.submit(sessionId, MAIN_BRANCH, t(gitlab.value ? "git.createMrPrompt" : "git.createPrPrompt"))
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t("command.failed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) submitting.value = false
  }
}

async function fix(): Promise<void> {
  if (submitting.value || unmounted || connection.phase !== "connected") return
  const found = pullRequest.value?.available === true ? pullRequest.value.pullRequest : null
  if (found === null || failed.value === undefined) return
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  submitting.value = true
  try {
    await requestFix(sessionId, found, failed.value)
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) toast.push({ tone: "danger", title: t("command.failed"), description: message(cause) })
  } finally {
    if (stillCurrent(sessionId, directory, token)) submitting.value = false
  }
}

/** Removes the worktree the Session runs in, then archives the Session and opens a new one in the main repository. */
async function removeWorktree(): Promise<void> {
  const found = status.value
  const sessionId = props.sessionId
  const directory = cwd.value
  const token = sessionGeneration
  if (found === undefined || removing.value || running.value || connection.phase !== "connected") return
  if (!await confirm.value?.open(t("git.removeConfirm", { path: found.root }), { confirmLabel: t("git.remove") })) return
  if (!stillCurrent(sessionId, directory, token) || removing.value || running.value || connection.phase !== "connected") return
  removing.value = true
  try {
    await git.removeWorktree(found.root)
    sessions.forgetWorkspace(found.root)
    if (connection.supports("session.archive")) await sessions.setArchived(sessionId, true)
    if (ui.lastSessionId === sessionId) ui.lastSessionId = undefined
    panes.close(sessionId)
    const currentRoute = router.currentRoute.value
    if (currentRoute.name === "chat-session" && currentRoute.params.sessionId === sessionId) {
      await router.replace({ name: "chat-new", query: { cwd: found.main } })
    }
  } catch (cause) {
    if (stillCurrent(sessionId, directory, token)) error.value = message(cause)
  } finally {
    if (stillCurrent(sessionId, directory, token)) removing.value = false
  }
}
</script>

<template>
  <div class="git-panel app-scroll-viewport" role="region" :aria-label="t('git.tab')">
    <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
    <p v-if="!status && loading" class="panel-empty" role="status">{{ t("common.loading") }}</p>

    <header v-if="status" class="git-top-bar">
      <GitFork :size="14" aria-hidden="true" />
      <strong class="git-branch" :title="status.branch">{{ status.branch ?? t("git.detached") }}</strong>
      <button v-if="status.branch" type="button" class="ui-icon-button git-copy-branch" data-variant="ghost" data-size="xs" :aria-label="t('git.copyBranch')" v-tooltip="t('git.copyBranch')" @click="copyBranch(status.branch)">
        <Copy aria-hidden="true" />
      </button>
      <span v-if="worktree" class="ui-badge" data-size="sm">{{ t("git.worktree") }}</span>
      <span class="git-top-actions">
        <button v-if="status.managed" type="button" class="ui-icon-button git-remove-worktree" data-variant="danger-ghost" data-size="xs" :disabled="removing || running || connection.phase !== 'connected'" :aria-label="t('git.removeWorktree')" v-tooltip="t('git.removeWorktree')" @click="removeWorktree">
          <Trash2 aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button git-refresh" data-variant="ghost" data-size="xs" :disabled="loading" :aria-label="t('git.refresh')" v-tooltip="t('git.refresh')" @click="refresh">
          <RefreshCw :class="{ 'is-spinning': loading }" aria-hidden="true" />
        </button>
      </span>
    </header>

    <section v-if="status" class="git-card">
      <dl class="git-facts">
        <div>
          <dt>{{ t("git.upstream") }}</dt>
          <dd v-if="status.upstream">
            <code>{{ status.upstream }}</code>
            <span class="git-ahead">
              <button v-if="status.ahead > 0" type="button" class="git-sync-chip" :disabled="syncing !== undefined || connection.phase !== 'connected'" v-tooltip="t('git.pushTerminalHint')" :aria-label="t('git.pushTerminalHint')" @click="syncUpstream('push')">↑{{ status.ahead }}</button>
              <span v-else class="git-ahead-zero">↑0</span>
              <button v-if="status.behind > 0" type="button" class="git-sync-chip" :disabled="syncing !== undefined || connection.phase !== 'connected'" v-tooltip="t('git.pullTerminalHint')" :aria-label="t('git.pullTerminalHint')" @click="syncUpstream('pull')">↓{{ status.behind }}</button>
              <span v-else class="git-ahead-zero">↓0</span>
            </span>
          </dd>
          <dd v-else>{{ t("git.noUpstream") }}</dd>
        </div>
        <div>
          <dt>{{ t("git.changes") }}</dt>
          <dd>{{ status.changed === 0 ? t("git.clean") : t("git.changed", { count: status.changed }, status.changed) }}</dd>
        </div>
        <div v-if="worktree">
          <dt>{{ t("git.location") }}</dt>
          <dd class="git-path"><code :title="status.root">{{ status.root }}</code><button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('git.copyPath')" v-tooltip="t('git.copyPath')" @click="copyPath(status.root)"><Copy aria-hidden="true" /></button></dd>
        </div>
        <div v-if="worktree">
          <dt>{{ t("git.mainRepository") }}</dt>
          <dd class="git-path"><code :title="status.main">{{ status.main }}</code></dd>
        </div>
      </dl>
    </section>

    <section v-if="treeMode" ref="gitTreeSection" class="git-card git-tree" tabindex="0" @keydown="onGitTreeKeydown">
      <header class="git-card-header">
        <FileDiff :size="14" aria-hidden="true" />
        <strong>{{ t("git.workingTree") }}</strong>
        <span v-if="treeCount > 0" class="ui-badge" data-size="sm">{{ treeCount }}</span>
        <div class="git-tree-head-actions">
          <button v-if="workingTree && (workingTree.staged.length > 0 || workingTree.unstaged.length > 0)" type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="reviewingTree || connection.phase !== 'connected'" :aria-busy="reviewingTree || undefined" @click="reviewWorkingTree">
            <LoaderCircle v-if="reviewingTree" class="is-spinning" aria-hidden="true" />
            <Sparkles v-else aria-hidden="true" />
            {{ t(workingTree.staged.length > 0 ? "git.reviewStaged" : "git.reviewChanges") }}
          </button>
          <button v-if="treeRows.length > 0" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="toggleAllTreeDiffs">{{ t(allTreeExpanded ? "git.collapseAll" : "git.expandAll") }}</button>
          <div ref="shortcutsWrap" class="git-shortcuts-wrap">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-expanded="shortcutsOpen" :aria-label="t('diff.legendTitle')" v-tooltip="t('diff.legendTitle')" @click="shortcutsOpen = !shortcutsOpen">
              <Keyboard aria-hidden="true" />
            </button>
            <div v-if="shortcutsOpen" class="ui-popover git-shortcuts-popover" role="dialog" :aria-label="t('diff.legendTitle')">
              <div class="git-legend-head">
                <strong>{{ t("diff.legendTitle") }}</strong>
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="shortcutsOpen = false"><X aria-hidden="true" /></button>
              </div>
              <dl class="git-legend-list">
                <div><dt><kbd class="ui-kbd">j</kbd><kbd class="ui-kbd">k</kbd></dt><dd>{{ t("diff.legendFiles") }}</dd></div>
                <div><dt><kbd class="ui-kbd">]</kbd><kbd class="ui-kbd">[</kbd></dt><dd>{{ t("diff.legendHunks") }}</dd></div>
                <div><dt><kbd class="ui-kbd">s</kbd><kbd class="ui-kbd">u</kbd></dt><dd>{{ t("diff.legendStage") }}</dd></div>
                <div><dt><kbd class="ui-kbd">d</kbd></dt><dd>{{ t("diff.legendMode") }}</dd></div>
                <div><dt><kbd class="ui-kbd">w</kbd></dt><dd>{{ t("diff.legendWrap") }}</dd></div>
                <div><dt><kbd class="ui-kbd">c</kbd></dt><dd>{{ t("diff.legendChangesOnly") }}</dd></div>
                <div><dt><kbd class="ui-kbd">o</kbd></dt><dd>{{ t("diff.legendOpen") }}</dd></div>
                <div><dt><kbd class="ui-kbd">↵</kbd></dt><dd>{{ t("diff.legendToggle") }}</dd></div>
              </dl>
            </div>
          </div>
        </div>
      </header>
      <p v-if="workingTreeError" class="ui-banner" data-tone="danger" role="alert">{{ workingTreeError }}</p>
      <div v-if="!workingTree && loading && !workingTreeError" class="ui-skeleton-stack" role="status" :aria-label="t('common.loading')">
        <span class="ui-skeleton ui-skeleton-line" style="width: 60%" />
        <span class="ui-skeleton ui-skeleton-line" style="width: 85%" />
      </div>
      <template v-else-if="workingTree">
        <form v-if="treeCount > 0" class="git-commit" @submit.prevent="submitCommit">
          <div class="git-commit-assist">
            <div class="git-commit-prefixes" role="group" :aria-label="t('git.commitPrefixes')">
              <button v-for="prefix in COMMIT_PREFIXES" :key="prefix" type="button" class="ui-chip" :aria-pressed="currentCommitPrefix === prefix" @click="applyCommitPrefix(prefix)">{{ prefix }}</button>
            </div>
            <span class="git-commit-ruler" :class="{ 'is-over': commitFirstLineLength > 72 }" :data-over="commitFirstLineLength > 72 ? '' : undefined" :aria-label="t('git.firstLineLength')">{{ commitFirstLineLength }} / 72</span>
          </div>
          <textarea
            ref="commitInput"
            v-model="commitMessage"
            class="ui-field git-commit-input"
            data-size="sm"
            rows="2"
            :placeholder="t('git.commitPlaceholder')"
            :aria-label="t('git.commitMessage')"
            :disabled="committing || generatingCommit"
            @keydown="onCommitKeydown"
          />
          <div class="git-commit-actions">
            <button type="submit" class="ui-button git-commit-primary" data-variant="primary" data-size="sm" :disabled="busy || commitMessage.trim() === '' || workingTree.staged.length === 0 || connection.phase !== 'connected'">
              <GitCommit aria-hidden="true" />{{ t("git.commit") }}<template v-if="workingTree.staged.length > 0"> ({{ workingTree.staged.length }})</template><kbd v-if="!needsStageAll" class="ui-kbd git-commit-kbd" aria-hidden="true">{{ commitKeys }}</kbd>
            </button>
            <button v-if="needsStageAll" type="button" class="ui-button git-commit-secondary" data-variant="secondary" data-size="sm" :disabled="busy || commitMessage.trim() === '' || connection.phase !== 'connected'" @click="stageAllAndCommit">
              {{ t("git.stageAllAndCommit") }}<kbd class="ui-kbd" aria-hidden="true">{{ commitKeys }}</kbd>
            </button>
            <button type="button" class="ui-button git-ai-commit" data-variant="ghost" data-size="sm" :disabled="busy || generatingCommit || connection.phase !== 'connected'" :aria-busy="generatingCommit || undefined" v-tooltip="t('git.aiCommit')" @click="askAiToCommit">
              <LoaderCircle v-if="generatingCommit" class="is-spinning" aria-hidden="true" />
              <Sparkles v-else aria-hidden="true" />
              {{ t(generatingCommit ? "git.aiCommitGenerating" : "git.aiCommit") }}
            </button>
          </div>
        </form>
        <p v-if="workingTree.truncated" class="git-note">{{ t("git.truncated") }}</p>
        <p v-if="treeCount === 0" class="git-note">{{ t("git.clean") }}</p>
        <div v-if="treeFilterVisible" class="git-tree-filter">
          <div class="ui-field-wrap">
            <Search :size="14" aria-hidden="true" />
            <input v-model="treeFilter" class="ui-field git-filter-input" data-size="xs" type="search" :placeholder="t('sessionChanges.filterPlaceholder')" :aria-label="t('sessionChanges.filter')" @keydown="onTreeFilterKeydown">
          </div>
          <button v-if="treeFilter !== ''" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.clearFilter')" v-tooltip="t('sidebar.clearFilter')" @click="clearTreeFilter">
            <X aria-hidden="true" />
          </button>
        </div>
        <p v-if="treeFilterVisible && treeFilterQuery !== '' && visibleTreeGroups.length === 0" class="git-note" role="status">{{ t("sessionChanges.noMatches") }}</p>
        <section v-for="group in visibleTreeGroups" :key="group.key" class="git-group">
          <header class="git-group-header">
            <h4>{{ group.title }}<span class="ui-badge" data-size="sm">{{ group.files.length }}</span></h4>
            <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="busy || connection.phase !== 'connected'" v-tooltip="treeFilterQuery !== '' ? `${group.action === 'stage' ? t('git.stageAll') : t('git.unstageAll')} (${group.files.length})` : undefined" @click="groupAction(group)">{{ group.action === "stage" ? t("git.stageAll") : t("git.unstageAll") }}<template v-if="treeFilterQuery !== ''"> ({{ group.files.length }})</template></button>
          </header>
          <div v-for="row in group.files" :key="row.key" class="git-file" :data-git-row="row.key" :data-active="activeGitRowKey === row.key ? '' : undefined" @pointerdown="activeGitRowKey = row.key">
            <div class="git-file-row">
              <button type="button" class="git-file-toggle" :aria-expanded="row.open" :title="row.file.path" @click="toggleDiff(group.staged, row.file)">
                <ChevronRight :size="14" :class="{ 'is-expanded': row.open }" aria-hidden="true" />
                <span class="ui-badge git-status" data-size="sm" :data-tone="statusTone(row.file.status)">{{ statusLabel(row.file.status) }}</span>
                <span class="git-file-path">{{ fileLabel(row.file) }}</span>
                <span v-if="row.file.binary" class="git-stat">{{ t("git.binary") }}</span>
                <template v-else>
                  <span v-if="row.file.added !== undefined" class="git-stat" data-tone="success">+{{ row.file.added }}</span>
                  <span v-if="row.file.removed !== undefined" class="git-stat" data-tone="danger">−{{ row.file.removed }}</span>
                </template>
              </button>
              <div class="git-file-actions">
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('diff.askFileReview')" v-tooltip="t('diff.askFileReview')" @click="askAiReviewFile(row, group.staged)">
                  <Sparkles aria-hidden="true" />
                </button>
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('sessionChanges.copyDiff')" v-tooltip="t('sessionChanges.copyDiff')" @click="copyTreeFileDiff(row, group.staged)">
                  <Copy aria-hidden="true" />
                </button>
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('git.openInFiles')" v-tooltip="t('git.openInFiles')" @click="openFileAt(row.file.path)">
                  <FileCode aria-hidden="true" />
                </button>
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="busy || connection.phase !== 'connected'" :aria-label="group.action === 'stage' ? t('git.stage') : t('git.unstage')" v-tooltip="group.action === 'stage' ? t('git.stage') : t('git.unstage')" @click="group.action === 'stage' ? stageFile(row.file) : unstageFile(row.file)">
                  <Plus v-if="group.action === 'stage'" aria-hidden="true" /><Minus v-else aria-hidden="true" />
                </button>
                <button v-if="git.discardAvailable && group.key !== 'staged' && row.file.status !== 'U'" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="busy || connection.phase !== 'connected'" :aria-label="group.key === 'untracked' ? t('git.discardUntracked') : t('git.discardUnstaged')" v-tooltip="group.key === 'untracked' ? t('git.discardUntracked') : t('git.discardUnstaged')" @click="discardFile(group, row.file)">
                  <RotateCcw aria-hidden="true" />
                </button>
              </div>
            </div>
            <div v-if="row.open" class="git-diff">
              <template v-if="row.diff?.status === 'failed'">
                <p class="git-diff-note" role="alert">{{ row.diff?.error }}</p>
              </template>
              <template v-else-if="row.diff?.status === 'loaded'">
                <template v-if="row.diff?.diff?.binary">
                  <p class="git-diff-note">{{ t("git.binaryFile") }}</p>
                </template>
                <template v-else>
                  <DiffLines
                    v-if="(row.diff?.lines?.length ?? 0) > 0"
                    :ref="(el) => trackGitDiffRef(row.key, el)"
                    :lines="row.diff?.lines ?? []"
                    numbered
                    pickable
                    jumpable
                    view-switch
                    :marked="marked(row.key, row.diff?.lines ?? [])"
                    :lang="fileLanguage(row.file.path)"
                    :hunk-actions="hunkActionsFor(group, row)"
                    :hunk-busy="busy || connection.phase !== 'connected'"
                    askable
                    @pick="pick(row.key, row.file.path, row.diff?.lines ?? [], $event)"
                    @jump="openFileAt(row.file.path, $event)"
                    @stage-hunk="applyHunk(row, 'stage', $event)"
                    @unstage-hunk="applyHunk(row, 'unstage', $event)"
                    @discard-hunk="discardHunk(row, $event)"
                    @ask-hunk="askAiHunk(row, $event)"
                  >
                    <template #after="{ index: line }">
                      <form v-if="drafting?.key === noteKey(row.key, line)" class="review-draft" @submit.prevent="saveNote">
                        <textarea ref="draftField" v-model="draftText" class="ui-field" rows="2" :placeholder="t('review.placeholder')" :aria-label="t('review.placeholder')" @keydown="onNoteKeydown($event); onNoteEscape($event)" />
                        <div class="review-draft-actions">
                          <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="drafting = undefined">{{ t("common.cancel") }}</button>
                          <button type="submit" class="ui-button" data-variant="secondary" data-size="sm">{{ t("review.save") }}</button>
                        </div>
                      </form>
                      <p v-else-if="noteAt(row.key, line)" class="review-note">
                        <MessageSquare :size="12" aria-hidden="true" />
                        <span>{{ noteAt(row.key, line)!.note }}</span>
                        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('review.remove')" v-tooltip="t('review.remove')" @click="ui.removeReviewNote(sessionId, noteKey(row.key, line))"><Trash2 aria-hidden="true" /></button>
                      </p>
                    </template>
                  </DiffLines>
                  <p v-else class="git-diff-note">{{ t("git.noDiff") }}</p>
                </template>
                <p v-if="row.diff?.diff?.truncated" class="git-diff-note">{{ t("git.diffTruncated") }}</p>
              </template>
              <p v-else class="git-diff-note" role="status">{{ t("common.loading") }}</p>
            </div>
          </div>
        </section>
      </template>
      <p v-else-if="!workingTreeError" class="git-note">{{ t("git.clean") }}</p>
    </section>

    <section v-if="git.logAvailable && treeMode" class="git-card git-history">
      <button type="button" class="git-card-header git-history-toggle" :aria-expanded="historyOpen" :aria-controls="historyListId" @click="toggleHistory">
        <History :size="14" aria-hidden="true" />
        <strong>{{ t("git.recentCommits") }}</strong>
        <span v-if="commits !== undefined && commits.length > 0" class="ui-badge" data-size="sm">{{ commits.length }}</span>
        <ChevronRight :size="14" class="git-history-chevron" :class="{ 'is-expanded': historyOpen }" aria-hidden="true" />
      </button>
      <template v-if="historyOpen">
        <p v-if="commitsError" class="ui-banner" data-tone="danger" role="alert">{{ commitsError }}</p>
        <p v-else-if="commitsLoading && commits === undefined" class="git-note" role="status">{{ t("common.loading") }}</p>
        <p v-else-if="commits !== undefined && commits.length === 0" class="git-note">{{ t("git.noCommits") }}</p>
        <template v-else-if="commits !== undefined">
          <div class="git-history-search">
            <div class="ui-field-wrap">
              <Search aria-hidden="true" />
              <input v-model="commitFilter" class="ui-field git-filter-input" type="search" spellcheck="false" :placeholder="t('git.searchCommits')" :aria-label="t('git.searchCommits')" @keydown="onCommitFilterKeydown" @compositionstart="commitFilterComposing = true" @compositionend="commitFilterComposing = false">
            </div>
            <button v-if="commitFilter !== ''" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.clearFilter')" v-tooltip="t('sidebar.clearFilter')" @click="clearCommitFilter">
              <X aria-hidden="true" />
            </button>
          </div>
          <p v-if="filteredCommits.length === 0" class="git-note" role="status">{{ t("git.noMatchingCommits") }}</p>
          <ul v-else :id="historyListId" class="git-history-list">
            <li v-for="entry in filteredCommits" :key="entry.hash" class="git-commit-item">
              <div class="git-commit-row">
                <button type="button" class="git-commit-toggle" :aria-expanded="isCommitOpen(entry.hash)" :aria-label="t('git.toggleCommit')" v-tooltip="t('git.toggleCommit')" @click="toggleCommit(entry)">
                  <ChevronRight :size="14" :class="{ 'is-expanded': isCommitOpen(entry.hash) }" aria-hidden="true" />
                </button>
                <button type="button" class="ui-badge git-commit-sha" data-size="sm" data-tone="primary" data-mono :aria-label="t('git.copyHash')" v-tooltip="t('git.copyHash')" @click="copyCommitHash(entry.shortHash)">
                  {{ entry.shortHash }}
                </button>
                <div class="git-commit-body" @click="toggleCommit(entry)">
                  <div class="git-commit-head">
                    <span class="git-commit-subject" :title="entry.subject">{{ entry.subject }}</span>
                  </div>
                  <div class="git-commit-meta">
                    <span class="git-commit-author">{{ entry.author }}</span>
                    <time :datetime="entry.date">{{ formatCommitTime(entry.date) }}</time>
                  </div>
                </div>
                <div class="git-commit-actions">
                  <button type="button" class="ui-icon-button git-commit-action" data-variant="ghost" data-size="xs" :aria-label="t('git.copyCommitPatch')" v-tooltip="t('git.copyCommitPatch')" @click.stop="copyCommitPatch(entry)">
                    <Check v-if="copiedCommit === entry.hash" aria-hidden="true" />
                    <Copy v-else aria-hidden="true" />
                  </button>
                  <button type="button" class="ui-icon-button git-commit-action" data-variant="ghost" data-size="xs" :aria-label="t('git.askAiAboutCommit')" v-tooltip="t('git.askAiAboutCommit')" @click.stop="askAiAboutCommit(entry)">
                    <MessageSquarePlus aria-hidden="true" />
                  </button>
                </div>
              </div>
              <div v-if="isCommitOpen(entry.hash)" class="git-diff">
                <template v-if="commitDiffs[entry.hash]?.status === 'failed'">
                  <p class="git-diff-note" role="alert">{{ commitDiffs[entry.hash]?.error }}</p>
                </template>
                <template v-else-if="commitDiffs[entry.hash]?.status === 'loaded'">
                  <div v-for="(file, fileIndex) in commitDiffs[entry.hash]?.files ?? []" :key="`${file.path}:${fileIndex}`" class="git-commit-file">
                    <button type="button" class="git-commit-file-header" :title="file.path" @click="openFileAt(file.path)">
                      <FileCode :size="12" aria-hidden="true" />
                      <span class="git-file-path">{{ file.path }}</span>
                      <span v-if="file.binary" class="git-stat">{{ t("git.binary") }}</span>
                      <template v-else>
                        <span class="git-stat" data-tone="success">+{{ file.added }}</span>
                        <span class="git-stat" data-tone="danger">−{{ file.removed }}</span>
                      </template>
                    </button>
                    <p v-if="file.binary" class="git-diff-note">{{ t("git.binaryFile") }}</p>
                    <DiffLines v-else-if="file.lines.length > 0" :lines="file.lines" numbered jumpable view-switch :lang="fileLanguage(file.path)" @jump="openFileAt(file.path, $event)" />
                    <p v-else class="git-diff-note">{{ t("git.noDiff") }}</p>
                  </div>
                  <p v-if="(commitDiffs[entry.hash]?.files?.length ?? 0) === 0" class="git-diff-note">{{ t("git.noDiff") }}</p>
                  <p v-if="commitDiffs[entry.hash]?.show?.truncated" class="git-diff-note">{{ t("git.diffTruncated") }}</p>
                </template>
                <p v-else class="git-diff-note" role="status">{{ t("common.loading") }}</p>
              </div>
            </li>
          </ul>
          <div v-if="commitHasMore && commits.length > 0" class="git-history-more">
            <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="commitsLoading" @click="loadMoreCommits">
              <LoaderCircle v-if="commitsLoading" class="is-spinning" aria-hidden="true" />
              {{ t("git.loadMoreCommits") }}
            </button>
          </div>
        </template>
      </template>
    </section>

    <section v-if="status" class="git-card">
      <header class="git-card-header">
        <GitPullRequest :size="14" aria-hidden="true" />
        <strong>{{ t(gitlab ? "git.mergeRequest" : "git.pullRequest") }}</strong>
      </header>
      <p v-if="pullRequest === undefined" class="git-note" role="status">{{ t("common.loading") }}</p>
      <p v-else-if="!pullRequest.available" class="git-note">{{ pullRequest.reason === "failed" ? pullRequest.message : t(`git.unavailable.${pullRequest.reason}`) }}</p>
      <template v-else-if="pullRequest.pullRequest">
        <div class="git-pr-head">
          <a v-if="pullRequest.pullRequest.url" class="git-pr-title" :href="pullRequest.pullRequest.url" target="_blank" rel="noopener noreferrer">
            <span>{{ gitlab ? "!" : "#" }}{{ pullRequest.pullRequest.number }} {{ pullRequest.pullRequest.title }}</span><ExternalLink :size="12" aria-hidden="true" />
          </a>
          <span v-else class="git-pr-title">
            <span>{{ gitlab ? "!" : "#" }}{{ pullRequest.pullRequest.number }} {{ pullRequest.pullRequest.title }}</span>
          </span>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="!pullRequest.pullRequest.url" :aria-label="t('git.copyPrLink')" v-tooltip="t('git.copyPrLink')" @click="copyPrLink(pullRequest.pullRequest.url)">
            <Copy aria-hidden="true" />
          </button>
        </div>
        <div class="git-pr-meta">
          <span class="ui-badge" data-size="sm" :data-tone="prTone(pullRequest.pullRequest.state, pullRequest.pullRequest.draft)">{{ pullRequest.pullRequest.draft && pullRequest.pullRequest.state === "open" ? t("git.prState.draft") : t(`git.prState.${pullRequest.pullRequest.state}`) }}</span>
          <span v-if="pullRequest.pullRequest.review" class="ui-badge" data-size="sm" :data-tone="pullRequest.pullRequest.review === 'approved' ? 'success' : pullRequest.pullRequest.review === 'changes_requested' ? 'warning' : undefined">{{ t(`git.review.${pullRequest.pullRequest.review}`) }}</span>
          <code class="git-refs">{{ pullRequest.pullRequest.base }} ← {{ pullRequest.pullRequest.head }}</code>
        </div>
        <p class="git-note">{{ checks.length === 0 ? t("git.noChecks") : tally }}</p>
        <ul v-if="checks.length" class="git-checks">
          <li v-for="(check, index) in checks" :key="index" :data-state="check.state">
            <LoaderCircle v-if="check.state === 'pending'" :size="14" class="is-spinning" aria-hidden="true" />
            <component :is="STATE_ICON[check.state]" v-else :size="14" aria-hidden="true" />
            <a v-if="check.url" :href="check.url" target="_blank" rel="noopener noreferrer">{{ check.name }}</a>
            <span v-else>{{ check.name }}</span>
          </li>
        </ul>
        <div v-if="pullRequest.pullRequest.state === 'open'" class="git-fix">
          <label class="ui-choice git-auto-fix"><button type="button" role="switch" class="ui-switch" :aria-checked="autoFixOn(sessionId)" @click="setAutoFix(sessionId, !autoFixOn(sessionId))" />{{ t("git.autoFix") }}</label>
          <button v-if="failed" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="running || submitting || connection.phase !== 'connected'" @click="fix"><Wrench aria-hidden="true" />{{ t("git.fix") }}</button>
        </div>
      </template>
      <template v-else>
        <p class="git-note">{{ t(gitlab ? "git.noMergeRequest" : "git.noPullRequest") }}</p>
        <button v-if="status.branch" type="button" class="ui-button git-action" data-variant="secondary" data-size="sm" :disabled="running || submitting || connection.phase !== 'connected'" @click="createPullRequest">{{ t(gitlab ? "git.createMr" : "git.createPr") }}</button>
      </template>
    </section>

    <footer v-if="notes.length" class="review-bar">
      <span>{{ t("review.count", { count: notes.length }, notes.length) }}</span>
      <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="ui.clearReviewNotes(sessionId)">{{ t("review.clear") }}</button>
      <button type="button" class="ui-button" data-variant="primary" data-size="sm" @click="putIntoComposer">{{ t("review.insert") }}</button>
    </footer>
    <ConfirmDialog ref="confirm" />
  </div>
</template>

<style scoped>
.git-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; gap: var(--space-3); padding: var(--space-3); overflow-y: auto; font-size: var(--text-sm); }
.git-card { display: flex; flex: none; flex-direction: column; gap: var(--space-2); padding: var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); }
.git-top-bar { position: sticky; top: calc(-1 * var(--space-3)); z-index: 2; display: flex; min-width: 0; align-items: center; gap: var(--space-2); margin: 0 calc(-1 * var(--space-3)); padding: var(--space-3) calc(var(--space-3) * 2); border-bottom: 1px solid var(--border); background: var(--background); }
.git-top-bar > svg { flex: none; color: var(--muted-foreground); }
.git-top-bar > .ui-badge { flex: none; }
.git-top-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; margin-left: auto; }
.git-card-header { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.git-card-header > svg { flex: none; color: var(--muted-foreground); }
.git-branch { min-width: 0; overflow: hidden; font-family: var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.git-copy-branch { flex: none; margin-left: calc(-1 * var(--space-1)); }
.git-tree > .git-card-header { flex-wrap: wrap; }
.git-tree > .git-card-header > strong { white-space: nowrap; }
.git-tree-head-actions { display: inline-flex; min-width: 0; max-width: 100%; flex: 0 1 auto; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: 2px; margin-left: auto; }
.git-shortcuts-wrap { position: relative; display: inline-flex; }
.git-shortcuts-popover { position: absolute; top: calc(100% + var(--space-1)); right: 0; z-index: var(--z-popover); width: 224px; padding: var(--space-2) var(--space-3); }
.git-legend-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: var(--space-2); font-size: var(--text-xs); }
.git-legend-list { display: grid; gap: 4px; margin: 0; font-size: var(--text-xs); }
.git-legend-list > div { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); }
.git-legend-list dt { display: inline-flex; align-items: center; gap: 3px; }
.git-legend-list dd { margin: 0; color: var(--muted-foreground); }
.git-commit-primary, .git-commit-secondary { gap: 6px; }
.git-commit-kbd { height: 16px; min-width: 16px; padding: 0 4px; border-color: color-mix(in oklab, var(--primary-foreground) 35%, transparent); background: color-mix(in oklab, var(--primary-foreground) 16%, transparent); color: var(--primary-foreground); }
.git-pr-head { display: flex; min-width: 0; align-items: center; gap: var(--space-1); }
.git-pr-head > .git-pr-title { flex: 1; }
.git-facts { display: grid; gap: var(--space-1); margin: 0; }
.git-facts > div { display: grid; grid-template-columns: 5em minmax(0, 1fr); gap: var(--space-2); align-items: baseline; }
.git-facts dt { color: var(--muted-foreground); }
.git-facts dd { display: flex; min-width: 0; align-items: center; gap: var(--space-2); margin: 0; }
.git-facts code, .git-refs { min-width: 0; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.git-ahead { display: inline-flex; flex: none; align-items: center; gap: 4px; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.git-ahead-zero { color: var(--muted-foreground); }
.git-sync-chip { display: inline-flex; height: 20px; align-items: center; justify-content: center; padding: 0 7px; border: 1px solid color-mix(in oklab, var(--primary) 42%, var(--border)); border-radius: var(--radius-pill); background: color-mix(in oklab, var(--primary) 10%, var(--card)); color: var(--primary-ink); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; line-height: 1.15; cursor: pointer; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.git-sync-chip:hover:not(:disabled) { border-color: var(--primary); background: color-mix(in oklab, var(--primary) 16%, var(--card)); }
.git-sync-chip:active:not(:disabled) { transform: scale(.97); }
.git-sync-chip:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.git-sync-chip:disabled { opacity: .55; cursor: default; }
.git-note { margin: 0; color: var(--muted-foreground); }
.git-pr-title { display: flex; min-width: 0; align-items: center; gap: var(--space-1); color: var(--foreground); font-weight: var(--weight-medium); text-decoration: none; }
.git-pr-title > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.git-pr-title:hover > span { text-decoration: underline; }
.git-pr-title > svg { flex: none; color: var(--muted-foreground); }
.git-pr-meta { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.git-refs { color: var(--muted-foreground); }
.git-fix { display: flex; min-width: 0; align-items: center; justify-content: space-between; gap: var(--space-2); }
.git-auto-fix { font-size: var(--text-sm); }
.git-checks { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; }
.git-checks li { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.git-checks li > svg { flex: none; color: var(--muted-foreground); }
.git-checks li[data-state="success"] > svg { color: var(--success); }
.git-checks li[data-state="failure"] > svg { color: var(--danger); }
.git-checks li[data-state="pending"] > svg { color: var(--warning); }
.git-checks a, .git-checks span { min-width: 0; overflow: hidden; color: var(--foreground); text-overflow: ellipsis; white-space: nowrap; }
.git-checks a:hover { text-decoration: underline; }
.git-action { align-self: flex-start; }
.git-tree { gap: var(--space-3); }
.git-commit { display: grid; min-width: 0; gap: var(--space-2); }
.git-commit-assist { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-1) var(--space-2); }
.git-commit-prefixes { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
.git-commit-ruler { flex: none; margin-left: auto; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.git-commit-ruler.is-over { color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); font-weight: var(--weight-medium); }
.git-commit-input { width: 100%; min-height: 56px; resize: vertical; }
.git-commit-actions { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.git-ai-commit { margin-left: auto; }
.git-tree-filter { display: flex; min-width: 0; align-items: center; gap: 2px; }
.git-tree-filter .ui-field-wrap { min-width: 0; flex: 1; }
.git-filter-input { height: var(--control-xs); font-size: var(--text-xs); }
.git-group { display: grid; min-width: 0; gap: var(--space-1); }
.git-group + .git-group { padding-top: var(--space-2); border-top: 1px solid var(--border); }
.git-group-header { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.git-group-header h4 { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-1); margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.git-file { min-width: 0; overflow: hidden; border: 1px solid var(--border); border-radius: var(--control-sm-radius); background: var(--background); }
.git-file-row { display: flex; min-width: 0; align-items: center; }
.git-file-toggle { display: flex; min-width: 0; min-height: var(--control-md); flex: 1; align-items: center; gap: var(--space-1); padding: var(--space-1) var(--space-2); border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.git-file-toggle:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.git-file-toggle > svg { flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.git-file-toggle > svg.is-expanded { transform: rotate(90deg); }
.git-status { min-width: 18px; padding: 0 4px; font-family: var(--font-mono); }
.git-file-path { min-width: 0; flex: 1; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.git-stat { flex: none; font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.git-stat[data-tone="success"] { color: var(--success); }
.git-stat[data-tone="danger"] { color: var(--danger); }
.git-file-actions { display: flex; flex: none; align-items: center; gap: 1px; padding-right: var(--space-1); }
.git-diff { border-top: 1px solid var(--border); overflow-x: auto; animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.git-diff-note { margin: 0; padding: var(--space-2) var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
.git-history-toggle { width: 100%; padding: 0; border: 0; background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.git-history-toggle:focus-visible { outline: none; box-shadow: var(--focus-ring); border-radius: var(--control-sm-radius); }
.git-history-chevron { margin-left: auto; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.git-history-chevron.is-expanded { transform: rotate(90deg); }
.git-history-search { display: flex; min-width: 0; align-items: center; gap: 2px; }
.git-history-search .ui-field-wrap { min-width: 0; flex: 1; }
.git-history-search .ui-field { padding-left: 28px; }
.git-history-more { display: flex; justify-content: center; padding-top: var(--space-1); }
.git-history-list { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.git-commit-item { min-width: 0; overflow: hidden; border: 1px solid var(--border); border-radius: var(--control-sm-radius); background: var(--background); }
.git-commit-row { display: flex; min-width: 0; align-items: flex-start; gap: var(--space-1); padding: var(--space-1) var(--space-2); cursor: pointer; transition: background-color var(--duration-hover) ease; }
.git-commit-row:hover { background: var(--hover); }
.git-commit-actions { display: inline-flex; flex: none; align-items: center; align-self: center; gap: 1px; }
.git-commit-action { opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.git-commit-row:is(:hover, :focus-within) .git-commit-action, .git-commit-action:focus-visible { opacity: 1; pointer-events: auto; }
@media (hover: none) { .git-commit-action { opacity: 1; pointer-events: auto; } }
.git-commit-toggle { display: inline-grid; width: 18px; height: 22px; flex: none; place-items: center; align-self: center; padding: 0; border: 0; border-radius: var(--control-xs-radius); background: transparent; color: inherit; cursor: pointer; }
.git-commit-toggle:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.git-commit-toggle > svg { color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.git-commit-toggle > svg.is-expanded { transform: rotate(90deg); }
.git-commit-body { display: grid; min-width: 0; flex: 1; gap: 2px; }
.git-commit-head { display: flex; min-width: 0; align-items: center; gap: var(--space-1); }
.git-commit-sha { flex: none; margin-top: 1px; border: 0; cursor: pointer; font-family: var(--font-mono); }
.git-commit-sha:hover, .git-commit-sha:focus-visible { background: color-mix(in oklab, var(--primary) 18%, transparent); outline: none; }
.git-commit-subject { min-width: 0; flex: 1; overflow: hidden; color: var(--foreground); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.git-commit-meta { display: flex; min-width: 0; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-2xs); }
.git-commit-author { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.git-commit-meta > time { flex: none; white-space: nowrap; }
.git-commit-file + .git-commit-file { border-top: 1px solid var(--border); }
.git-commit-file-header { display: flex; min-width: 0; width: 100%; align-items: center; gap: var(--space-1); padding: var(--space-1) var(--space-3); border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-xs); text-align: left; cursor: pointer; }
.git-commit-file-header:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.git-commit-file-header > svg { flex: none; color: var(--muted-foreground); }
.review-draft { display: grid; gap: var(--space-2); margin: var(--space-1) var(--space-3) var(--space-2); font-family: var(--font-sans); }
.review-draft > .ui-field { width: 100%; resize: vertical; }
.review-draft-actions { display: flex; justify-content: flex-end; gap: var(--space-1); }
.review-note { display: flex; align-items: flex-start; gap: var(--space-2); margin: var(--space-1) var(--space-3) var(--space-2); padding: var(--space-1) var(--space-2); border-radius: var(--control-sm-radius); background: color-mix(in oklab, var(--warning) 12%, transparent); font: var(--text-sm)/var(--leading-relaxed) var(--font-sans); white-space: pre-wrap; }
.review-note > svg { flex: none; margin-top: 4px; color: var(--warning); }
.review-note > span { min-width: 0; flex: 1; overflow-wrap: anywhere; }
.review-bar { position: sticky; bottom: calc(-1 * var(--space-3)); z-index: 2; display: flex; flex: none; align-items: center; gap: var(--space-2); margin: 0 calc(-1 * var(--space-3)) calc(-1 * var(--space-3)); padding: var(--space-2) var(--space-3); border-top: 1px solid var(--border); background: var(--background); font-size: var(--text-sm); }
.review-bar > span { margin-right: auto; color: var(--muted-foreground); }
@media (prefers-reduced-motion: reduce) {
  .git-sync-chip, .git-file-toggle > svg, .git-history-chevron, .git-commit-row, .git-commit-action, .git-commit-toggle > svg { transition: none; }
  .git-sync-chip:active:not(:disabled) { transform: none; }
  .git-diff, .git-history-list { animation: none; }
}
</style>
