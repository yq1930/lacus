<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, provide, ref, shallowRef, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { AtSign, CaseSensitive, Check, ChevronDown, ChevronRight, ChevronUp, Code, Copy, ExternalLink, Eye, FolderOpen, ListTree, MessageSquarePlus, Pencil, RefreshCw, Regex, Replace, ReplaceAll, Search, Sparkles, Undo2, WrapText, X } from "lucide-vue-next"
import { codeToTokens } from "../../../vendor/shiki-web"
import { copyText } from "../../../clipboard"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
import { canChooseWorkspace, openWorkspacePath } from "../../../desktop"
import { keyText, shortcutContext, withKeys } from "../../../app/shortcuts"
import { formatBytes } from "../../../rpc/storage"
import { normalize, useFilesStore, type OpenFile } from "../../../stores/files"
import { useConnectionStore } from "../../../stores/connection"
import { useGitStore } from "../../../stores/git"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import DiffLines from "../../../components/DiffLines.vue"
import { parseGitDiff } from "../../../rpc/git"
import { RpcError } from "../../../rpc/client"
import { diffLines as buildDiffLines, type DiffLine } from "../../session/transcript/tool-display"
import ImageContextMenu from "../../../components/ImageContextMenu.vue"
import { LINK_CONTEXT } from "../../../components/link-context"
import { fileLink } from "../../../mentions"
import FileEditor from "./FileEditor.vue"
import { extractSymbols, type FileSymbol } from "./file-symbols"
import { fileLanguage } from "./file-language"
import { selectionQuote, selectionRef } from "./selection-quote"
import { useDiffListKeyboard } from "../changes/useDiffListKeyboard"

/**
 * One open file of the detail panel's file view: its numbered lines, a Markdown
 * or SVG preview, or its image. An editable text file can be edited in place and
 * saved; selected lines can be added to the Session's message.
 */
const props = defineProps<{ sessionId: string; file: OpenFile }>()
const emit = defineEmits<{ revealFolder: [folder: string] }>()
const { t } = useI18n()
const files = useFilesStore()
const connection = useConnectionStore()
const git = useGitStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const code = ref<HTMLElement>()
const scroller = ref<HTMLElement>()
const root = ref<HTMLElement>()
const editor = ref<InstanceType<typeof FileEditor>>()
const diffViewer = ref<InstanceType<typeof DiffLines>>()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const view = computed(() => props.file.view)
const text = computed(() => view.value?.kind === "text" ? view.value.text : undefined)
const label = computed(() => view.value?.relativePath ?? props.file.path)
const languageLabel = computed(() => fileLanguage(props.file.path))
const fileSizeLabel = computed(() => view.value?.kind === "text" ? formatBytes(view.value.size) : undefined)
type EditorCaret = { line: number; column: number; selectedChars: number; selectedLines: number; indent: string }
const caret = ref<EditorCaret>({ line: 1, column: 1, selectedChars: 0, selectedLines: 0, indent: "" })
const lineJumpOpen = ref(false)
const lineQuery = ref("")
const lineJumpInput = ref<HTMLInputElement>()
const breadcrumbs = computed(() => {
  const shown = label.value.replace(/\\/g, "/")
  const parts = shown.split("/").filter(Boolean)
  let path = shown.startsWith("/") ? "/" : ""
  return parts.map((name, index) => {
    path = path === "" ? name : path.endsWith("/") ? `${path}${name}` : `${path}/${name}`
    return { name, path, dir: index < parts.length - 1 }
  })
})
/** The file's own name, which a saved copy of its picture takes. */
const fileName = computed(() => props.file.path.split("/").at(-1) ?? "image")
const imageMenu = ref<InstanceType<typeof ImageContextMenu>>()
/** The kind of Office file whose text, as `read` gives it to the model, is shown in its place. */
const converted = computed(() => view.value?.kind === "text" ? view.value.converted : undefined)
/** A Word document's or a presentation's text is Markdown, as `read` writes it. */
const markdown = computed(() => /\.(md|markdown|mdx)$/i.test(props.file.path) || converted.value === "docx" || converted.value === "pptx")
const previewable = computed(() => text.value !== undefined && (markdown.value || /\.svg$/i.test(props.file.path)))
const mode = ref<"preview" | "source">(previewable.value && props.file.target === undefined ? "preview" : "source")
const editable = computed(() => view.value?.kind === "text" && view.value.editable && files.supports(props.sessionId, "session.files.save"))
const editing = computed(() => props.file.editing === true && editable.value)
const editorText = computed(() => props.file.draft ?? normalize(text.value ?? ""))
const dirty = computed(() => props.file.draft !== undefined)
const draftView = ref<"edit" | "diff">("edit")
const draftDiff = shallowRef<DiffLine[]>()
let draftDiffTimer: ReturnType<typeof setTimeout> | undefined
function recomputeDraftDiff(): void {
  if (!editing.value || props.file.draft === undefined || text.value === undefined) {
    draftDiff.value = undefined
    return
  }
  draftDiff.value = buildDiffLines({ oldText: normalize(text.value), newText: props.file.draft }, undefined)
}
watch([editing, () => props.file.draft, text, draftView], ([isEditing, draft, baseText, viewMode], prev) => {
  clearTimeout(draftDiffTimer)
  draftDiffTimer = undefined
  if (!isEditing || draft === undefined || baseText === undefined) {
    draftDiff.value = undefined
    return
  }
  // Compute immediately when opening diff view or switching files; debounce while typing in edit mode.
  if (viewMode === "diff" || prev === undefined || prev[0] !== isEditing || prev[2] !== baseText) {
    recomputeDraftDiff()
    return
  }
  draftDiffTimer = setTimeout(() => {
    draftDiffTimer = undefined
    recomputeDraftDiff()
  }, 260)
}, { immediate: true })
const draftStats = computed(() => {
  const lines = draftDiff.value ?? []
  let added = 0
  let removed = 0
  for (const line of lines) {
    if (line.sign === "+") added++
    else if (line.sign === "-") removed++
  }
  return { added, removed }
})
const mac = shortcutContext().mac
const saveKey = keyText("cmd+s", mac)
const highlighted = shallowRef<string[]>()
const HIGHLIGHT_MAX_CHARS = 256 * 1024
let job = 0
let scrolled: string | number | undefined
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)
const relativePath = computed(() => {
  if (view.value?.relativePath !== undefined) return view.value.relativePath.replace(/\\/g, "/").replace(/^(?:\.\/)+/, "")
  const root = cwd.value
  const path = props.file.path.replace(/\\/g, "/")
  if (root === undefined) return undefined
  const base = root.replace(/\\/g, "/").replace(/\/+$/, "")
  if (base === "") return path.replace(/^(?:\.\/)+/, "")
  return path.startsWith(`${base}/`) ? path.slice(base.length + 1).replace(/^(?:\.\/)+/, "") : undefined
})
const gitChanges = computed(() => cwd.value === undefined ? undefined : git.changesFor(cwd.value))
const gitStatus = computed(() => relativePath.value === undefined || gitChanges.value === undefined ? undefined : gitChanges.value[relativePath.value])
const repoRelativePath = computed(() => cwd.value === undefined || relativePath.value === undefined ? undefined : git.repoPath(cwd.value, relativePath.value) ?? relativePath.value)
const diffAvailable = computed(() => git.changesAvailable && view.value?.kind === "text" && text.value !== undefined && cwd.value !== undefined && repoRelativePath.value !== undefined && gitStatus.value !== undefined)
const fileMode = ref<"code" | "diff">("code")
const diffStaged = ref(false)
const diffLines = ref<DiffLine[]>()
const rawDiffText = ref("")
const diffLoading = ref(false)
const diffError = ref("")
const diffTruncated = ref(false)
const diffBinary = ref(false)
const hunkBusy = ref(false)
let diffSeq = 0
let unmounted = false
const changesRevision = computed(() => {
  const root = cwd.value
  return root === undefined ? 0 : git.changesRevision[root.replace(/\\/g, "/").replace(/\/+$/, "")] ?? 0
})
const codeJump = ref<{ line: number; endLine?: number; seq: number }>()
let codeJumpSeq = 0

async function loadGitDiff(explicitTarget?: string): Promise<void> {
  const root = cwd.value
  const target = explicitTarget ?? repoRelativePath.value
  if (root === undefined || target === undefined) return
  const request = ++diffSeq
  diffLoading.value = true
  diffError.value = ""
  try {
    const found = await git.diff(root, target, diffStaged.value)
    if (request !== diffSeq || unmounted) return
    diffBinary.value = found.binary
    diffTruncated.value = found.truncated
    rawDiffText.value = found.diff
    diffLines.value = parseGitDiff(found.diff)
  } catch (cause) {
    if (request !== diffSeq || unmounted) return
    diffError.value = failure(cause)
    rawDiffText.value = ""
    diffLines.value = undefined
    diffBinary.value = false
    diffTruncated.value = false
  } finally {
    if (request === diffSeq && !unmounted) diffLoading.value = false
  }
}

const diffScopeStatus = computed(() => cwd.value === undefined || relativePath.value === undefined ? undefined : git.changeStatus(cwd.value, relativePath.value, diffStaged.value))

const fileHunkActions = computed<readonly ("stage" | "unstage" | "discard")[]>(() => {
  const status = diffScopeStatus.value ?? gitStatus.value
  if (!git.applyPatchAvailable || diffBinary.value || diffTruncated.value || status === undefined || status === "?" || status === "R" || status === "C" || status === "U") return []
  return diffStaged.value ? ["unstage"] : ["stage", "discard"]
})

function hunkFilePatch(hunk: { header: string; patch: string }): string {
  const relative = repoRelativePath.value ?? relativePath.value ?? label.value
  const status = diffScopeStatus.value ?? gitStatus.value
  let oldHeader = status === "A" || status === "?" ? "/dev/null" : `a/${relative}`
  let newHeader = status === "D" ? "/dev/null" : `b/${relative}`
  for (const line of rawDiffText.value.split("\n")) {
    if (line.startsWith("--- ")) oldHeader = line.slice(4)
    else if (line.startsWith("+++ ")) { newHeader = line.slice(4); break }
  }
  const body = hunk.patch.endsWith("\n") ? hunk.patch : `${hunk.patch}\n`
  return `--- ${oldHeader}\n+++ ${newHeader}\n${body}`
}

async function applyFileHunk(modeAction: "stage" | "unstage" | "discard", hunk: { header: string; patch: string }): Promise<void> {
  const root = cwd.value
  const relative = relativePath.value
  const target = repoRelativePath.value
  if (root === undefined || relative === undefined || target === undefined || !git.applyPatchAvailable || hunkBusy.value || connection.phase !== "connected") return
  if (modeAction === "discard") {
    const ok = await confirm.value?.open(t("diff.discardHunkConfirm"), { confirmLabel: t("git.discard"), variant: "danger" })
    if (!ok || unmounted || cwd.value !== root || relativePath.value !== relative || repoRelativePath.value !== target || hunkBusy.value) return
  }
  hunkBusy.value = true
  try {
    await git.applyPatch(root, target, hunkFilePatch(hunk), modeAction)
    if (unmounted) return
    if (modeAction === "discard") {
      toast.push({ tone: "success", title: t("git.discarded"), description: relative })
      await files.reload(props.sessionId, props.file.path)
    }
    const refreshed = await git.changes(root).then(() => true, () => false)
    if (unmounted || cwd.value !== root || relativePath.value !== relative) return
    if (refreshed && !diffAvailable.value) {
      fileMode.value = "code"
      return
    }
    if (fileMode.value === "diff") await loadGitDiff(target)
  } catch (cause) {
    if (!unmounted) {
      const titleKey = modeAction === "stage" ? "git.stageFailed" : modeAction === "unstage" ? "git.unstageFailed" : "git.discardFailed"
      toast.push({ tone: "danger", title: t(titleKey), description: failure(cause) })
    }
  } finally {
    if (!unmounted) hunkBusy.value = false
  }
}

function diffFenceFor(text: string): string {
  let maxRun = 0
  for (const match of text.matchAll(/`+/g)) {
    if (match[0].length > maxRun) maxRun = match[0].length
  }
  return "`".repeat(Math.max(3, maxRun + 1))
}

function askAiHunk(hunk: { header: string; patch: string }): void {
  const patch = hunkFilePatch(hunk)
  const clipped = patch.length <= 12_000 ? patch : `${patch.slice(0, 12_000)}\n${t("diff.promptTruncated")}`
  const fence = diffFenceFor(clipped)
  ui.requestComposerInsert(props.sessionId, `${fileLink(`@${label.value}`, props.file.path)}\n${t("diff.askHunkPrompt")}\n\n${fence}diff\n${clipped}\n${fence}`)
}

function askAiReviewFileDiff(): void {
  const textDiff = rawDiffText.value
  if (textDiff.trim() === "") {
    toast.push({ tone: "info", title: t("git.noDiff") })
    return
  }
  const clipped = textDiff.length <= 12_000 ? textDiff : `${textDiff.slice(0, 12_000)}\n${t("diff.promptTruncated")}`
  const fence = diffFenceFor(clipped)
  ui.requestComposerInsert(props.sessionId, `${fileLink(`@${label.value}`, props.file.path)}\n${t("diff.askFileReviewPrompt")}\n\n${fence}diff\n${clipped}\n${fence}`)
}

function showCode(): void {
  fileMode.value = "code"
  if (previewable.value && mode.value !== "source") mode.value = "source"
}

function showDiff(): void {
  if (!diffAvailable.value || editing.value) return
  fileMode.value = "diff"
}

function jumpToCodeLine(line: number): void {
  fileMode.value = "code"
  if (previewable.value && mode.value !== "source") mode.value = "source"
  codeJump.value = { line, seq: ++codeJumpSeq }
}

const crumbNav = ref<HTMLElement>()
const crumbTrack = ref<HTMLElement>()
const crumbTruncated = ref(false)
let crumbObserver: ResizeObserver | undefined

function onCaret(value: EditorCaret): void {
  caret.value = value
}

function openLineJump(): void {
  lineJumpOpen.value = true
  lineQuery.value = editing.value ? String(caret.value.line) : selected.value !== undefined ? String(selected.value.line) : ""
  void nextTick(() => {
    lineJumpInput.value?.focus()
    lineJumpInput.value?.select?.()
  })
}

function closeLineJump(): void {
  lineJumpOpen.value = false
  lineQuery.value = ""
}

function submitLineJump(): void {
  const raw = lineQuery.value.trim().replace(/^:/, "")
  if (!/^\d+$/.test(raw)) return
  const line = Number(raw)
  if (!Number.isSafeInteger(line) || line < 1) return
  if (editing.value) {
    editor.value?.focusLine(line)
  } else {
    const maxLine = Math.max(1, lines.value.length)
    jumpToCodeLine(Math.min(line, maxLine))
  }
  closeLineJump()
}

function onLineJumpKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    closeLineJump()
    return
  }
  if (event.key !== "Enter") return
  event.preventDefault()
  event.stopPropagation()
  submitLineJump()
}

function updateCrumbFit(): void {
  const nav = crumbNav.value
  const track = crumbTrack.value
  if (nav === undefined || track === undefined) return
  crumbTruncated.value = track.getBoundingClientRect().width > nav.clientWidth + 1
}

function observeBreadcrumb(): void {
  updateCrumbFit()
  if (typeof ResizeObserver !== "function" || crumbNav.value === undefined) return
  crumbObserver?.disconnect()
  crumbObserver = new ResizeObserver(updateCrumbFit)
  crumbObserver.observe(crumbNav.value)
}

watch(label, async () => {
  await nextTick()
  updateCrumbFit()
})

provide(LINK_CONTEXT, computed(() => ({ sessionId: props.sessionId, base: props.file.path.slice(0, props.file.path.lastIndexOf("/")) || "/", filePane: true, fromFile: true })))

const lines = computed(() => {
  const value = text.value
  if (value === undefined) return []
  const split = value.split(/\r\n|\r|\n/)
  if (split.length > 1 && split.at(-1) === "") split.pop()
  return split
})

const findOpen = ref(false)
const outlineOpen = ref(false)
const outlineQuery = ref("")
const outlineIndex = ref(0)
const outlineInput = ref<HTMLInputElement>()
const outlineList = ref<HTMLElement>()
const outlineRoot = ref<HTMLElement>()
const outlineTrigger = ref<HTMLButtonElement>()
const outlineId = useId()
const activeText = computed(() => editing.value ? editorText.value : text.value)
const searchLines = computed(() => !findOpen.value ? lines.value : editing.value ? editorText.value.split("\n") : lines.value)
const symbols = shallowRef<ReturnType<typeof extractSymbols>>([])
let symbolsTimer: ReturnType<typeof setTimeout> | undefined
watch([activeText, () => props.file.path, editing, outlineOpen], ([source, path, isEditing, isOutlineOpen], prev) => {
  clearTimeout(symbolsTimer)
  symbolsTimer = undefined
  if (source === undefined) {
    symbols.value = []
    return
  }
  if (!isEditing || isOutlineOpen || prev === undefined || prev[1] !== path || prev[2] !== isEditing) {
    symbols.value = extractSymbols(source, path)
    return
  }
  symbolsTimer = setTimeout(() => {
    symbolsTimer = undefined
    const latest = activeText.value
    symbols.value = latest === undefined ? [] : extractSymbols(latest, props.file.path)
  }, 300)
}, { immediate: true })
const outlineAvailable = computed(() => symbols.value.length >= 2 && (editing.value ? draftView.value === "edit" : fileMode.value === "code"))
const filteredSymbols = computed(() => {
  const query = outlineQuery.value.trim().toLowerCase()
  if (query === "") return symbols.value
  return symbols.value.filter((symbol) => symbol.name.toLowerCase().includes(query) || symbol.kind.toLowerCase().includes(query))
})
watch(outlineQuery, () => { outlineIndex.value = 0 })
watch(filteredSymbols, (list) => { if (outlineIndex.value >= list.length) outlineIndex.value = Math.max(0, list.length - 1) })
watch(outlineAvailable, (available) => { if (!available) closeOutline() })

function closeOutline(): void {
  outlineOpen.value = false
  outlineQuery.value = ""
}

async function toggleOutline(): Promise<void> {
  if (outlineOpen.value) {
    closeOutline()
    return
  }
  if (!outlineAvailable.value) return
  outlineOpen.value = true
  outlineQuery.value = ""
  outlineIndex.value = 0
  await nextTick()
  outlineInput.value?.focus()
}

function jumpToSymbol(symbol: FileSymbol): void {
  closeOutline()
  if (editing.value) {
    if (draftView.value !== "edit") draftView.value = "edit"
    void nextTick(() => editor.value?.focusLine(symbol.line))
    return
  }
  if (fileMode.value !== "code") fileMode.value = "code"
  if (mode.value !== "source") mode.value = "source"
  void nextTick(() => {
    const container = code.value
    if (container === undefined) return
    for (const row of container.querySelectorAll(".is-outline-target")) row.classList.remove("is-outline-target")
    const row = container.children[symbol.line - 1]
    if (!(row instanceof HTMLElement)) return
    row.classList.add("is-outline-target")
    if (scroller.value !== undefined) scroller.value.scrollTop = Math.max(0, row.offsetTop - (scroller.value.clientHeight - row.offsetHeight) / 2)
  })
}

function onOutlineKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  const list = filteredSymbols.value
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (list.length === 0) return
    event.preventDefault()
    outlineIndex.value = (outlineIndex.value + (event.key === "ArrowDown" ? 1 : -1) + list.length) % list.length
    const index = outlineIndex.value
    void nextTick(() => outlineList.value?.querySelector<HTMLElement>(`[data-outline-index="${index}"]`)?.scrollIntoView?.({ block: "nearest" }))
    return
  }
  if (event.key === "Enter") {
    const symbol = list[outlineIndex.value]
    if (symbol === undefined) return
    event.preventDefault()
    jumpToSymbol(symbol)
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    closeOutline()
    outlineTrigger.value?.focus()
  }
}

function onOutlineOutside(event: PointerEvent): void {
  if (!outlineOpen.value) return
  const target = event.target
  if (target instanceof Node && outlineRoot.value?.contains(target)) return
  closeOutline()
}
const findQuery = ref("")
const findMatchCase = ref(false)
const findRegex = ref(false)
const findIndex = ref(0)
const findInput = ref<HTMLInputElement>()
const replaceOpen = ref(false)
const replaceQuery = ref("")
const replaceInput = ref<HTMLInputElement>()
const replaceCursor = ref<{ line: number; col: number }>()
const jumpLine = ref<number>()
const jumpSeq = ref(0)
const canFind = computed(() => activeText.value !== undefined && (editing.value ? draftView.value === "edit" : mode.value === "source" && fileMode.value === "code"))
function lineJumpNumber(query: string): number | undefined {
  const match = /^:([1-9]\d*)$/.exec(query.trim())
  if (match === null) return undefined
  const line = Number(match[1])
  return Number.isSafeInteger(line) ? line : undefined
}
const lineJumpTarget = computed(() => lineJumpNumber(findQuery.value))
function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
}
const findResult = computed<{ matches: number[]; invalid: boolean }>(() => {
  const query = findQuery.value
  if (query === "" || lineJumpNumber(query) !== undefined) return { matches: [], invalid: false }
  let pattern: RegExp
  try {
    pattern = new RegExp(findRegex.value ? query : escapeRegExp(query), findMatchCase.value ? "g" : "gi")
  } catch {
    return { matches: [], invalid: true }
  }
  return {
    matches: searchLines.value.flatMap((line, index) => findNextNonEmptyMatch(pattern, line, 0) !== null ? [index + 1] : []),
    invalid: false,
  }
})
const findMatches = computed(() => findResult.value.matches)
const findInvalid = computed(() => findResult.value.invalid)
const findError = computed(() => findInvalid.value ? t("files.findInvalidRegex") : "")
const currentFindLine = computed(() => !findOpen.value ? undefined : jumpLine.value ?? findMatches.value[findIndex.value])
const findMatchPosition = computed(() => ({
  current: findMatches.value.length === 0 ? 0 : Math.min(findIndex.value + 1, findMatches.value.length),
  total: findMatches.value.length,
}))
const findCount = computed(() => {
  if (lineJumpTarget.value !== undefined) return searchLines.value.length === 0 ? "" : `:${lineJumpTarget.value} / ${searchLines.value.length}`
  if (findQuery.value === "" || findInvalid.value) return ""
  return t("files.findCount", findMatchPosition.value)
})
const findNavSeq = ref(0)
watch(findQuery, () => {
  findIndex.value = 0
  jumpLine.value = undefined
  replaceCursor.value = undefined
  findNavSeq.value++
})
let preserveReplaceCursor = false
watch([findIndex, findMatchCase, findRegex, findOpen], () => {
  if (preserveReplaceCursor) {
    preserveReplaceCursor = false
    return
  }
  replaceCursor.value = undefined
})
watch([findMatchCase, findRegex], () => {
  findNavSeq.value++
})
watch(findMatches, (matches) => {
  if (matches.length === 0) findIndex.value = 0
  else if (findIndex.value >= matches.length) findIndex.value = 0
})
watch(canFind, (available) => { if (!available) findOpen.value = false })

function escapeHtml(value: string): string {
  return value.replace(/[&<>"]/g, (ch) => ch === "&" ? "&amp;" : ch === "<" ? "&lt;" : ch === ">" ? "&gt;" : "&quot;")
}

const html = computed(() => {
  const rich = highlighted.value
  return lines.value.map((line, index) => `<div class="file-line" data-n="${index + 1}"><span class="file-text">${rich?.[index] ?? escapeHtml(line)}</span></div>`).join("")
})
const svgSource = computed(() => text.value === undefined ? "" : `data:image/svg+xml;charset=utf-8,${encodeURIComponent(text.value)}`)

let highlightPending = false
let interruptedHighlight = false
let interruptedDiff = false
let interruptedDraftDiff = false
let interruptedSymbols = false

async function runHighlight(value: string | undefined): Promise<void> {
  const request = ++job
  highlighted.value = undefined
  highlightPending = false
  const lang = fileLanguage(props.file.path)
  if (value === undefined || lang === undefined || value.length > HIGHLIGHT_MAX_CHARS) return
  highlightPending = true
  try {
    const { tokens } = await codeToTokens(value, { lang, themes: { light: "vitesse-light", dark: "vitesse-dark" }, defaultColor: false })
    if (request !== job || unmounted) return
    highlighted.value = tokens.map((line) => line.map((token) => {
      const style = Object.entries(token.htmlStyle ?? {}).map(([key, color]) => `${key}:${color}`).join(";")
      return `<span style="${escapeHtml(style)}">${escapeHtml(token.content)}</span>`
    }).join(""))
  } catch {
    // An unbundled grammar leaves the file plain.
  } finally {
    if (request === job) highlightPending = false
  }
}

watch(text, (value) => { void runHighlight(value) }, { immediate: true })

watch(() => props.file.target?.seq, (seq) => { if (seq !== undefined) mode.value = "source" })
// A file whose text arrives after the viewer opened shows as it would have.
watch(previewable, (now, before) => { if (now && !before && props.file.target === undefined) mode.value = "preview" })
watch(editing, (now) => {
  if (now) {
    mode.value = "source"
    fileMode.value = "code"
    codeJump.value = undefined
  } else {
    draftView.value = "edit"
    replaceOpen.value = false
  }
  selected.value = undefined
})
watch(dirty, (now) => { if (!now) draftView.value = "edit" })

watch([html, () => props.file.target?.seq, () => codeJump.value?.seq, mode, fileMode], async () => {
  await nextTick()
  const container = code.value
  if (container === undefined) return
  for (const row of container.querySelectorAll("[data-target]")) row.removeAttribute("data-target")
  const target = codeJump.value ?? props.file.target
  if (target === undefined) return
  const rows = container.children
  for (let n = target.line; n <= (target.endLine ?? target.line) && n <= rows.length; n++) rows[n - 1]?.setAttribute("data-target", "")
  const row = rows[Math.min(target.line, rows.length) - 1]
  const key = codeJump.value !== undefined ? `jump:${codeJump.value.seq}` : target.seq
  if (scrolled === key || !(row instanceof HTMLElement) || scroller.value === undefined) return
  scrolled = key
  scroller.value.scrollTop = Math.max(0, row.offsetTop - (scroller.value.clientHeight - row.offsetHeight) / 2)
}, { immediate: true, flush: "post" })

watch([html, findOpen, findMatches, findIndex, jumpLine, jumpSeq, editing, findNavSeq], (now, before) => {
  const moved = now[1] !== before[1] || now[4] !== before[4] || now[5] !== before[5] || now[7] !== before[7]
  if (editing.value) {
    const targetLine = currentFindLine.value
    if (moved && findOpen.value && targetLine !== undefined) {
      void nextTick(() => editor.value?.scrollToLine(targetLine))
    }
    return
  }
  const container = code.value
  if (container === undefined) return
  for (const row of container.querySelectorAll(".is-find-match, .is-find-current")) row.classList.remove("is-find-match", "is-find-current")
  if (!findOpen.value) return
  const rows = container.children
  for (const line of findMatches.value) rows[line - 1]?.classList.add("is-find-match")
  const currentLine = jumpLine.value ?? findMatches.value[findIndex.value]
  const row = currentLine === undefined ? undefined : rows[currentLine - 1]
  if (row === undefined) return
  row.classList.add("is-find-current")
  if (!moved || !(row instanceof HTMLElement) || scroller.value === undefined) return
  scroller.value.scrollTop = Math.max(0, row.offsetTop - (scroller.value.clientHeight - row.offsetHeight) / 2)
}, { flush: "post" })

function failure(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

async function openExternally(reveal: boolean): Promise<void> {
  try {
    await openWorkspacePath(props.file.path, reveal)
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: failure(cause) })
  }
}

async function copyPath(event?: MouseEvent): Promise<void> {
  const relative = view.value?.relativePath ?? props.file.path
  const value = event?.altKey === true ? props.file.path : relative
  try {
    await copyText(value)
    toast.push({ tone: "success", title: t("chat.pathCopied"), description: value })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function onCrumbClick(event: MouseEvent, folder: string): Promise<void> {
  if (event.altKey) {
    event.preventDefault()
    await copyCrumb(folder)
    return
  }
  emit("revealFolder", folder)
}

async function copyCrumb(path: string): Promise<void> {
  try {
    await copyText(path)
    toast.push({ tone: "success", title: t("chat.pathCopied"), description: path })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function onCrumbFileClick(event: MouseEvent, path: string): void {
  if (!event.altKey) return
  event.preventDefault()
  void copyCrumb(path)
}

function mentionFile(): void {
  ui.requestComposerInsert(props.sessionId, fileLink(`@${label.value}`, props.file.path))
}

function quoteLineToChat(): void {
  const line = Math.max(1, caret.value.line)
  const range = `L${line}`
  ui.requestComposerInsert(props.sessionId, fileLink(`@${label.value}:${range}`, `${props.file.path}#${range}`))
}

async function openFind(): Promise<void> {
  if (activeText.value === undefined) return
  if (editing.value) {
    if (draftView.value !== "edit") draftView.value = "edit"
  } else {
    if (fileMode.value !== "code") fileMode.value = "code"
    if (mode.value !== "source") mode.value = "source"
  }
  findOpen.value = true
  findNavSeq.value++
  await nextTick()
  findInput.value?.focus()
  findInput.value?.select?.()
}

function closeFind(): void {
  const restoreLine = editing.value ? currentFindLine.value : undefined
  findOpen.value = false
  replaceOpen.value = false
  findQuery.value = ""
  findIndex.value = 0
  jumpLine.value = undefined
  if (restoreLine !== undefined) void nextTick(() => editor.value?.focusLine(restoreLine))
}

async function openReplace(): Promise<void> {
  if (!editing.value || activeText.value === undefined) return
  if (draftView.value !== "edit") draftView.value = "edit"
  findOpen.value = true
  replaceOpen.value = true
  await nextTick()
  if (findQuery.value !== "") {
    replaceInput.value?.focus()
    replaceInput.value?.select?.()
  } else {
    findInput.value?.focus()
    findInput.value?.select?.()
  }
}

function buildReplaceRegex(global: boolean): RegExp | null {
  const query = findQuery.value
  if (query === "" || lineJumpNumber(query) !== undefined || findInvalid.value) return null
  const flags = `${global ? "g" : ""}${findMatchCase.value ? "" : "i"}${findRegex.value ? "m" : ""}`
  try {
    return new RegExp(findRegex.value ? query : escapeRegExp(query), flags)
  } catch {
    return null
  }
}

/** Expands standard regex replacement tokens ($&, $$, $`, $', $n, $<name>) against a full-source match. */
function expandRegexReplacement(template: string, match: RegExpExecArray, input: string): string {
  let out = ""
  for (let i = 0; i < template.length; i++) {
    const ch = template[i]!
    if (ch !== "$" || i + 1 >= template.length) {
      out += ch
      continue
    }
    const next = template[i + 1]!
    if (next === "$") {
      out += "$"
      i++
    } else if (next === "&") {
      out += match[0]
      i++
    } else if (next === "`") {
      out += input.slice(0, match.index)
      i++
    } else if (next === "'") {
      out += input.slice(match.index + match[0].length)
      i++
    } else if (next === "<" && match.groups !== undefined) {
      const end = template.indexOf(">", i + 2)
      if (end !== -1) {
        const name = template.slice(i + 2, end)
        out += match.groups[name] ?? ""
        i = end
      } else {
        out += ch
      }
    } else if (next >= "0" && next <= "9") {
      const two = i + 2 < template.length && template[i + 2]! >= "0" && template[i + 2]! <= "9"
        ? Number(template.slice(i + 1, i + 3))
        : -1
      if (two >= 1 && two < match.length) {
        out += match[two] ?? ""
        i += 2
      } else {
        const one = Number(next)
        if (one >= 1 && one < match.length) {
          out += match[one] ?? ""
          i++
        } else {
          out += ch
        }
      }
    } else {
      out += ch
    }
  }
  return out
}

function findNextNonEmptyMatch(regex: RegExp, line: string, startCol: number): RegExpExecArray | null {
  regex.lastIndex = Math.min(Math.max(startCol, 0), line.length)
  for (;;) {
    const match = regex.exec(line)
    if (match === null) return null
    if (match[0].length > 0) return match
    if (match.index >= line.length) return null
    regex.lastIndex = match.index + 1
  }
}

function replaceCurrent(): void {
  if (!editing.value || findMatches.value.length === 0) return
  const lineNumber = currentFindLine.value ?? findMatches.value[0]
  if (lineNumber === undefined) return
  const regex = buildReplaceRegex(true)
  if (regex === null) return
  const source = editorText.value
  const allLines = source.split("\n")
  const lineIndex = lineNumber - 1
  const currentLine = allLines[lineIndex]
  if (currentLine === undefined) return
  let lineOffset = 0
  for (let i = 0; i < lineIndex; i++) lineOffset += allLines[i]!.length + 1
  const startCol = replaceCursor.value?.line === lineNumber ? Math.min(replaceCursor.value.col, currentLine.length) : 0
  let match = findNextNonEmptyMatch(regex, currentLine, startCol)
  if (match === null && startCol > 0) {
    // No remaining matches on this line after the cursor; step to next matching line if available.
    if (findMatches.value.length > 1) {
      replaceCursor.value = undefined
      stepFind(1)
      return
    }
    match = findNextNonEmptyMatch(regex, currentLine, 0)
  }
  if (match === null || match[0].length === 0) return
  const replacement = replaceQuery.value
  const nextText = findRegex.value
    ? expandRegexReplacement(replacement, match, currentLine)
    : replacement
  const absStart = lineOffset + match.index
  const absEnd = absStart + match[0].length
  if (editor.value?.replaceRange(absStart, absEnd, nextText) !== true) {
    const nextSource = `${source.slice(0, absStart)}${nextText}${source.slice(absEnd)}`
    files.setDraft(props.sessionId, props.file.path, nextSource)
  }
  const suffix = currentLine.slice(match.index + match[0].length)
  const lastNewline = nextText.lastIndexOf("\n")
  const addedLines = lastNewline === -1 ? 0 : nextText.split("\n").length - 1
  const probeLine = lastNewline === -1
    ? `${currentLine.slice(0, match.index)}${nextText}${suffix}`
    : `${nextText.slice(lastNewline + 1)}${suffix}`
  const nextCol = lastNewline === -1
    ? match.index + nextText.length
    : nextText.length - lastNewline - 1
  const probe = buildReplaceRegex(true)
  const moreOnLine = probe !== null && findNextNonEmptyMatch(probe, probeLine, nextCol) !== null
  if (moreOnLine) {
    const targetLine = lineNumber + addedLines
    replaceCursor.value = { line: targetLine, col: nextCol }
    if (addedLines > 0) {
      void nextTick(() => {
        const idx = findMatches.value.indexOf(targetLine)
        if (idx !== -1 && findIndex.value !== idx) {
          preserveReplaceCursor = true
          findIndex.value = idx
        }
        findNavSeq.value++
      })
    }
  } else {
    replaceCursor.value = undefined
    // If any line in [lineNumber, targetLine] still matches (e.g., replacement contains query), advance past targetLine.
    const targetLine = lineNumber + addedLines
    void nextTick(() => {
      if (findMatches.value.length <= 1) {
        findNavSeq.value++
        return
      }
      if (findMatches.value.some((line) => line >= lineNumber && line <= targetLine)) {
        const nextIdx = findMatches.value.findIndex((line) => line > targetLine)
        findIndex.value = nextIdx === -1 ? 0 : nextIdx
      }
      findNavSeq.value++
    })
  }
}

function replaceAll(): void {
  if (!editing.value || findMatches.value.length === 0) return
  const regex = buildReplaceRegex(true)
  if (regex === null) return
  const source = editorText.value
  const replacement = replaceQuery.value
  let count = 0
  const lines = source.split("\n")
  const replacedLines = lines.map((line) => {
    let out = ""
    let lastIndex = 0
    for (;;) {
      const match = findNextNonEmptyMatch(regex, line, lastIndex)
      if (match === null) break
      count++
      out += line.slice(lastIndex, match.index)
      out += findRegex.value
        ? expandRegexReplacement(replacement, match, line)
        : replacement
      lastIndex = match.index + match[0].length
    }
    return lastIndex === 0 ? line : `${out}${line.slice(lastIndex)}`
  })
  if (count === 0) return
  const result = replacedLines.join("\n")
  replaceCursor.value = undefined
  if (editor.value?.replaceRange(0, source.length, result) !== true) {
    files.setDraft(props.sessionId, props.file.path, result)
  }
  toast.push({ tone: "success", title: t("files.replacedCount", { count }, count) })
}

function onReplaceKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Enter") {
    event.preventDefault()
    if (event.metaKey || event.ctrlKey) replaceAll()
    else replaceCurrent()
  } else if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    closeFind()
  }
}

watch(fileMode, (current) => {
  if (current === "diff" && findOpen.value) closeFind()
})

function stepFind(step: 1 | -1): void {
  const total = findMatches.value.length
  if (total === 0) return
  findIndex.value = (findIndex.value + step + total) % total
  findNavSeq.value++
}

function toggleMatchCase(): void {
  findMatchCase.value = !findMatchCase.value
  findInput.value?.focus()
}

function toggleFindRegex(): void {
  findRegex.value = !findRegex.value
  findInput.value?.focus()
}

function isFindStep(event: KeyboardEvent): boolean {
  return (mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey) && !event.altKey && event.key.toLowerCase() === "g"
}

function onFindKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Enter") {
    event.preventDefault()
    const requested = lineJumpNumber(findQuery.value)
    if (requested !== undefined) {
      if (requested >= 1 && requested <= searchLines.value.length) {
        jumpLine.value = requested
        jumpSeq.value++
        if (editing.value) void nextTick(() => editor.value?.focusLine(requested))
      }
      return
    }
    stepFind(event.shiftKey ? -1 : 1)
  } else if (isFindStep(event)) {
    event.preventDefault()
    stepFind(event.shiftKey ? -1 : 1)
  } else if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    closeFind()
  }
}

/** ⌘G/⇧⌘G for find stepping and ⌘H/Ctrl+H for edit-mode find & replace while this file holds focus. */
function onWindowKey(event: KeyboardEvent): void {
  if (root.value?.isConnected !== true) return
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (typeof document !== "undefined" && document.querySelector("dialog[open]") !== null) return
  const active = document.activeElement
  const inside = active !== null && active !== undefined && root.value.contains(active)
  const bodyOwned = panes?.focused === true && active === document.body
  if (!inside && !bodyOwned) return
  if (
    !editing.value
    && selected.value !== undefined
    && files.supports(props.sessionId, "session.files.read")
    && event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey
    && (event.code !== "" ? event.code === "KeyL" : event.key.toLowerCase() === "l")
  ) {
    event.preventDefault()
    referenceLines()
    return
  }
  const isReplace = editing.value && draftView.value === "edit"
    && (mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey)
    && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "h"
  if (isReplace) {
    event.preventDefault()
    void openReplace()
    return
  }
  if (!findOpen.value || !isFindStep(event)) return
  event.preventDefault()
  stepFind(event.shiftKey ? -1 : 1)
}

/** Edits the file where it is shown: the same scroll, the caret on the first line in view. */
async function startEditing(): Promise<void> {
  const top = scroller.value?.scrollTop ?? 0
  const rows = [...(code.value?.children ?? [])] as HTMLElement[]
  const first = rows.find((row) => row.offsetTop + row.offsetHeight > top)
  files.edit(props.sessionId, props.file.path)
  await nextTick()
  if (scroller.value !== undefined) scroller.value.scrollTop = top
  editor.value?.focusLine(Number(first?.dataset.n ?? 1))
}

async function save(force = false): Promise<void> {
  if (!dirty.value || props.file.saving) return
  try {
    await files.save(props.sessionId, props.file.path, force)
  } catch (cause) {
    // The conflict banner already answers a turned-away save over a changed file; every other failure needs its notice.
    const conflict = !force && cause instanceof RpcError && cause.appError === "file_changed"
    if (!conflict) toast.push({ tone: "danger", title: t("files.saveFailed"), description: failure(cause) })
  }
}

/** Leaves editing, asking first when there are unsaved changes. */
async function stopEditing(): Promise<void> {
  const sessionId = props.sessionId
  const path = props.file.path
  if (dirty.value && !await confirm.value?.open(t("files.discardConfirm", { name: label.value }), { confirmLabel: t("files.discard") })) return
  if (unmounted || !viewerActive || props.sessionId !== sessionId || props.file.path !== path) return
  if (dirty.value) await files.discard(sessionId, path)
  else files.finish(sessionId, path)
}

async function discardChanges(): Promise<void> {
  const sessionId = props.sessionId
  const path = props.file.path
  if (!await confirm.value?.open(t("files.discardConfirm", { name: label.value }), { confirmLabel: t("files.discard") })) return
  if (unmounted || !viewerActive || props.sessionId !== sessionId || props.file.path !== path) return
  await files.discard(sessionId, path)
}

/** The selected lines of the file, and where to offer adding them to the message. */
const selected = ref<{ line: number; endLine: number; text: string; top: number; fromGutter?: boolean }>()
/** Visible scroll metrics used to keep the selection bar inside the viewport. */
const selectionViewport = ref({ top: 0, left: 0, width: 0, height: 0 })
const SELECTION_BAR_HEIGHT = 34
const SELECTION_MARGIN = 12
const gutterAnchor = ref<number>()

function updateSelectionViewport(): void {
  const element = scroller.value
  if (element === undefined) return
  selectionViewport.value = {
    top: element.scrollTop,
    left: element.scrollLeft,
    width: element.clientWidth,
    height: element.clientHeight,
  }
}

const selectionStyle = computed(() => {
  const found = selected.value
  if (found === undefined) return undefined
  const viewport = selectionViewport.value
  const minTop = viewport.top + 4
  const maxTop = Math.max(minTop, viewport.top + viewport.height - SELECTION_BAR_HEIGHT - 4)
  const top = Math.min(Math.max(found.top + 4, minTop), maxTop)
  return { top: `${top}px`, right: `${SELECTION_MARGIN - viewport.left}px` }
})

function onBodyScroll(): void {
  updateSelectionViewport()
}

function rowBottom(line: number): number | undefined {
  const row = scroller.value?.querySelector<HTMLElement>(`.file-line[data-n="${line}"]`)
  return row === null || row === undefined ? undefined : row.offsetTop + row.offsetHeight
}

function rowOf(node: Node | null): number | undefined {
  const element = node instanceof Element ? node : node?.parentElement
  const row = element?.closest<HTMLElement>(".file-line")
  return row?.dataset.n === undefined ? undefined : Number(row.dataset.n)
}

/** Reads the selection: the editor's, or the page's within the shown lines. */
function readSelection(): void {
  const previous = selected.value
  let found: { line: number; endLine: number; text: string } | undefined
  if (editing.value) {
    found = editor.value?.selection()
  } else {
    const selection = document.getSelection()
    const container = code.value
    if (selection !== null && !selection.isCollapsed && container !== undefined && selection.rangeCount > 0) {
      const range = selection.getRangeAt(0)
      if (container.contains(range.commonAncestorContainer)) {
        const line = rowOf(range.startContainer) ?? 1
        const endLine = rowOf(range.endContainer) ?? lines.value.length
        const value = selection.toString()
        if (value.trim() !== "") found = { line, endLine: Math.max(line, range.endOffset === 0 && range.endContainer !== range.startContainer ? endLine - 1 : endLine), text: value }
      }
    } else if (previous?.fromGutter === true && selection?.isCollapsed === true) {
      updateSelectionViewport()
      return
    }
  }
  const top = found === undefined ? undefined : rowBottom(found.endLine)
  selected.value = found === undefined || top === undefined ? undefined : { ...found, top }
  updateSelectionViewport()
}

function clearSelectionUI(): void {
  selected.value = undefined
  if (editing.value) editor.value?.collapse()
  else document.getSelection()?.removeAllRanges()
}

function referenceLines(): void {
  const found = selected.value
  if (found === undefined) return
  ui.requestComposerInsert(props.sessionId, selectionRef({ path: props.file.path, label: label.value, line: found.line, endLine: found.endLine }))
  clearSelectionUI()
}

async function copyLineReference(): Promise<void> {
  const found = selected.value
  if (found === undefined) return
  const range = found.endLine > found.line ? `L${found.line}-L${found.endLine}` : `L${found.line}`
  const refText = `${label.value}:${range}`
  try {
    await copyText(refText)
    toast.push({ tone: "success", title: t("files.lineRefCopied"), description: refText })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

watch([fileMode, draftView, mode], () => {
  selected.value = undefined
})

function addToMessage(): void {
  const found = selected.value
  if (found === undefined) return
  ui.requestComposerInsert(props.sessionId, selectionQuote({ path: props.file.path, label: label.value, line: found.line, endLine: found.endLine, text: found.text, lang: fileLanguage(props.file.path) }))
  clearSelectionUI()
}

function askAiSelection(): void {
  const found = selected.value
  if (found === undefined) return
  const quoted = selectionQuote({ path: props.file.path, label: label.value, line: found.line, endLine: found.endLine, text: found.text, lang: fileLanguage(props.file.path) })
  ui.requestComposerInsert(props.sessionId, `${t("files.askSelectionPrompt")}\n\n${quoted}`)
  clearSelectionUI()
}

/** The gutter's width, including its padding, measured from the row's text column. */
function gutterWidth(row: HTMLElement): number {
  const text = row.querySelector<HTMLElement>(".file-text")
  if (text !== null) {
    const width = text.getBoundingClientRect().left - row.getBoundingClientRect().left
    if (Number.isFinite(width) && width > 0) return width
  }
  if (typeof getComputedStyle !== "function") return 0
  const style = getComputedStyle(row, "::before")
  return (Number.parseFloat(style.width) || 0) + (Number.parseFloat(style.paddingLeft) || 0) + (Number.parseFloat(style.paddingRight) || 0)
}

function selectLineRange(start: number, end: number): void {
  const first = Math.min(start, end)
  const last = Math.max(start, end)
  const rows = code.value?.children
  if (rows !== undefined && typeof document.createRange === "function") {
    const firstRow = rows[first - 1]
    const lastRow = rows[last - 1]
    const selection = document.getSelection()
    if (selection !== null && firstRow instanceof Element && lastRow instanceof Element) {
      const firstText = firstRow.querySelector(".file-text") ?? firstRow
      const lastText = lastRow.querySelector(".file-text") ?? lastRow
      try {
        const range = document.createRange()
        range.setStart(firstText, 0)
        const lastNode = lastText.lastChild
        if (lastNode !== null && lastNode.nodeType === 3) range.setEnd(lastNode, (lastNode.textContent ?? "").length)
        else range.setEnd(lastText, lastText.childNodes.length)
        selection.removeAllRanges()
        selection.addRange(range)
      } catch {
        // Rows hidden by virtualization can leave the DOM range unset; the action bar still names the lines.
      }
    }
  }
  const top = rowBottom(last)
  if (top !== undefined) selected.value = { line: first, endLine: last, text: lines.value.slice(first - 1, last).join("\n"), top, fromGutter: true }
  updateSelectionViewport()
}

function inGutter(event: MouseEvent, target: Element, row: HTMLElement): boolean {
  const bounds = scroller.value?.getBoundingClientRect()
  if (bounds === undefined) return false
  const width = gutterWidth(row)
  return width > 0
    ? event.clientX >= bounds.left - 1 && event.clientX <= bounds.left + width + 1
    : target.closest(".file-text") === null
}

function onBodyMousedown(event: MouseEvent): void {
  if (event.button !== 0 || editing.value || mode.value !== "source" || text.value === undefined) return
  const target = event.target
  if (!(target instanceof Element)) return
  if (target.closest(".file-toolbar, .file-find, .file-add-selection") !== null) return
  const row = target.closest<HTMLElement>(".file-line")
  if (row !== null && code.value?.contains(row) === true && inGutter(event, target, row)) {
    event.preventDefault()
    return
  }
  if (selected.value?.fromGutter === true) selected.value = undefined
}

function onDocumentPointerDown(event: PointerEvent): void {
  if (selected.value?.fromGutter !== true) return
  const target = event.target
  if (target instanceof Element && target.closest(".file-body, .file-status") !== null) return
  selected.value = undefined
}

function onBodyClick(event: MouseEvent): void {
  if (editing.value || mode.value !== "source" || text.value === undefined) return
  const target = event.target
  if (!(target instanceof Element)) return
  if (target.closest(".file-toolbar, .file-find, .file-add-selection") !== null) return
  const row = target.closest<HTMLElement>(".file-line")
  if (row === null || code.value === undefined || !code.value.contains(row)) return
  if (!inGutter(event, target, row)) return
  const line = Number(row.dataset.n)
  if (!Number.isFinite(line) || line < 1) return
  event.preventDefault()
  const anchor = gutterAnchor.value
  if (event.shiftKey && anchor !== undefined) {
    selectLineRange(anchor, line)
  } else {
    gutterAnchor.value = line
    selectLineRange(line, line)
  }
}

function onSelectionChange(): void {
  if (!editing.value) readSelection()
}

watch(() => files.wrap, () => {
  void nextTick(() => {
    if (selected.value !== undefined) {
      const top = rowBottom(selected.value.endLine)
      if (top !== undefined) selected.value = { ...selected.value, top }
    }
    updateSelectionViewport()
  })
})

let viewportObserver: ResizeObserver | undefined
let listening = false
function attachListeners(): void {
  if (listening) return
  listening = true
  document.addEventListener("selectionchange", onSelectionChange)
  document.addEventListener("pointerdown", onDocumentPointerDown, true)
  document.addEventListener("pointerdown", onOutlineOutside, true)
  window.addEventListener?.("resize", updateSelectionViewport)
  window.addEventListener?.("keydown", onWindowKey)
  if (typeof ResizeObserver === "function" && scroller.value !== undefined) {
    viewportObserver = new ResizeObserver(() => updateSelectionViewport())
    viewportObserver.observe(scroller.value)
  }
  updateSelectionViewport()
}
function detachListeners(): void {
  if (!listening) return
  listening = false
  document.removeEventListener("selectionchange", onSelectionChange)
  document.removeEventListener("pointerdown", onDocumentPointerDown, true)
  document.removeEventListener("pointerdown", onOutlineOutside, true)
  window.removeEventListener?.("resize", updateSelectionViewport)
  window.removeEventListener?.("keydown", onWindowKey)
  viewportObserver?.disconnect()
  viewportObserver = undefined
}
function clearPendingWork(fromDeactivate: boolean): void {
  if (fromDeactivate) {
    interruptedDraftDiff = interruptedDraftDiff || draftDiffTimer !== undefined
    interruptedSymbols = interruptedSymbols || symbolsTimer !== undefined
    interruptedHighlight = interruptedHighlight || highlightPending
    interruptedDiff = interruptedDiff || diffLoading.value
  } else {
    interruptedDraftDiff = false
    interruptedSymbols = false
    interruptedHighlight = false
    interruptedDiff = false
  }
  clearTimeout(draftDiffTimer)
  draftDiffTimer = undefined
  clearTimeout(symbolsTimer)
  symbolsTimer = undefined
  ++job
  highlightPending = false
  ++diffSeq
  diffLoading.value = false
}
let viewerActive = false
let staleGitChanges = false
onMounted(() => {
  viewerActive = true
  attachListeners()
  observeBreadcrumb()
  void nextTick(updateCrumbFit)
  if (git.changesAvailable && cwd.value !== undefined && git.changesFor(cwd.value) === undefined) {
    void git.changes(cwd.value).catch(() => undefined)
  }
})
onActivated(() => {
  unmounted = false
  viewerActive = true
  attachListeners()
  observeBreadcrumb()
  void nextTick(updateCrumbFit)
  if (staleGitChanges) {
    staleGitChanges = false
    if (git.changesAvailable && cwd.value !== undefined && git.changesFor(cwd.value) === undefined) {
      void git.changes(cwd.value).catch(() => undefined)
    }
  }
  if (interruptedDraftDiff) {
    interruptedDraftDiff = false
    recomputeDraftDiff()
  }
  if (interruptedSymbols) {
    interruptedSymbols = false
    const latest = activeText.value
    symbols.value = latest === undefined ? [] : extractSymbols(latest, props.file.path)
  }
  if (interruptedHighlight) {
    interruptedHighlight = false
    if (text.value !== undefined && highlighted.value === undefined) void runHighlight(text.value)
  }
  if (interruptedDiff || diffLines.value === undefined) {
    interruptedDiff = false
    if (fileMode.value === "diff" && diffAvailable.value) void loadGitDiff()
  }
})
onDeactivated(() => {
  viewerActive = false
  clearPendingWork(true)
  detachListeners()
  closeOutline()
  crumbObserver?.disconnect()
  crumbObserver = undefined
})
onBeforeUnmount(() => {
  unmounted = true
  viewerActive = false
  clearPendingWork(false)
  detachListeners()
  crumbObserver?.disconnect()
  crumbObserver = undefined
})
watch([fileMode, diffStaged, changesRevision, relativePath, cwd, gitChanges, editing], () => {
  if (editing.value) {
    fileMode.value = "code"
    return
  }
  const path = relativePath.value
  if (path === undefined || (gitChanges.value !== undefined && gitChanges.value[path] === undefined)) {
    if (fileMode.value === "diff") fileMode.value = "code"
    return
  }
  if (fileMode.value === "diff" && diffAvailable.value) {
    if (!viewerActive) {
      interruptedDiff = true
      return
    }
    void loadGitDiff()
  }
})
watch([cwd, () => git.changesAvailable, changesRevision], ([root, available]) => {
  if (!available || root === undefined || git.changesFor(root) !== undefined) return
  if (!viewerActive) {
    staleGitChanges = true
    return
  }
  void git.changes(root).catch(() => undefined)
})
watch(() => connection.phase, (phase, before) => {
  if (phase !== "connected" || before === "connected") return
  if (fileMode.value === "diff" && diffError.value !== "" && diffAvailable.value) {
    if (!viewerActive) {
      interruptedDiff = true
      return
    }
    void loadGitDiff()
  }
})
watch(() => props.file.target?.seq, () => { codeJump.value = undefined })
watch(() => props.file.path, () => {
  fileMode.value = "code"
  diffStaged.value = false
  codeJump.value = undefined
  rawDiffText.value = ""
  diffLines.value = undefined
  diffError.value = ""
  diffBinary.value = false
  diffTruncated.value = false
  diffLoading.value = false
  ++diffSeq
})
async function openOutline(): Promise<void> {
  if (!outlineAvailable.value) return
  if (!outlineOpen.value) await toggleOutline()
}

const onDiffKeydown = useDiffListKeyboard({
  root,
  disabled: () => fileMode.value !== "diff" || editing.value,
  onMoveHunk: (step) => diffViewer.value?.goToHunk(step),
  onToggleDiffMode: () => diffViewer.value?.toggleMode(),
  onStage: () => {
    if (diffStaged.value || !fileHunkActions.value.includes("stage")) return
    const payload = diffViewer.value?.activeHunkPayload()
    if (payload !== undefined) void applyFileHunk("stage", payload)
  },
  onUnstage: () => {
    if (!diffStaged.value || !fileHunkActions.value.includes("unstage")) return
    const payload = diffViewer.value?.activeHunkPayload()
    if (payload !== undefined) void applyFileHunk("unstage", payload)
  },
})

defineExpose({ openFind, openOutline })
</script>

<template>
  <div ref="root" class="file-viewer">
    <ConfirmDialog ref="confirm" />
    <ImageContextMenu ref="imageMenu" />
    <div class="file-toolbar">
      <nav ref="crumbNav" class="file-breadcrumb" :data-truncated="crumbTruncated ? '' : undefined" :aria-label="t('files.pathBreadcrumb')">
        <span v-if="crumbTruncated" class="file-crumb-more" aria-hidden="true">…</span>
        <div ref="crumbTrack" class="file-crumb-track">
          <template v-for="(crumb, index) in breadcrumbs" :key="crumb.path">
            <span v-if="index > 0" class="file-crumb-sep" aria-hidden="true">›</span>
            <button v-if="crumb.dir" type="button" class="file-crumb-dir" :title="t('files.revealFolder', { path: crumb.path })" @click="onCrumbClick($event, crumb.path)">{{ crumb.name }}</button>
            <span v-else class="file-crumb-file" :title="file.path" @click="onCrumbFileClick($event, crumb.path)">{{ crumb.name }}</span>
          </template>
        </div>
      </nav>
      <div class="panel-tab-actions">
        <div v-if="outlineAvailable" ref="outlineRoot" class="file-outline">
          <button ref="outlineTrigger" type="button" class="ui-button file-outline-trigger" data-variant="ghost" data-size="xs" :aria-expanded="outlineOpen" aria-haspopup="listbox" v-tooltip="t('files.outline')" @click="toggleOutline">
            <ListTree aria-hidden="true" /><span>{{ t("files.outline") }}</span>
          </button>
          <div v-if="outlineOpen" class="ui-popover file-outline-menu">
            <label class="ui-menu-search">
              <Search aria-hidden="true" />
              <input ref="outlineInput" v-model="outlineQuery" type="text" role="combobox" spellcheck="false" autocapitalize="off" :placeholder="t('files.outlineFilter')" :aria-label="t('files.outlineFilter')" aria-expanded="true" :aria-controls="`${outlineId}-list`" :aria-activedescendant="filteredSymbols.length > 0 ? `${outlineId}-${outlineIndex}` : undefined" @keydown="onOutlineKeydown">
            </label>
            <div :id="`${outlineId}-list`" ref="outlineList" class="file-outline-list" role="listbox" :aria-label="t('files.outline')">
              <p v-if="filteredSymbols.length === 0" class="file-outline-empty" role="status">{{ t("files.outlineEmpty") }}</p>
              <button
                v-for="(symbol, index) in filteredSymbols"
                :id="`${outlineId}-${index}`"
                :key="`${symbol.line}:${symbol.name}:${index}`"
                type="button"
                role="option"
                class="ui-menu-item file-outline-item"
                :aria-selected="index === outlineIndex"
                :data-highlighted="index === outlineIndex ? '' : undefined"
                :data-outline-index="index"
                :style="{ '--outline-depth': symbol.depth }"
                @mousedown.prevent
                @mouseenter="outlineIndex = index"
                @click="jumpToSymbol(symbol)"
              >
                <span class="file-outline-kind">{{ symbol.kind }}</span>
                <span class="file-outline-name">{{ symbol.name }}</span>
                <span class="file-outline-line">{{ symbol.line }}</span>
              </button>
            </div>
          </div>
        </div>
        <div v-if="diffAvailable && !editing" class="ui-segmented file-mode-switch" role="group" :aria-label="t('files.viewMode')">
          <button type="button" :aria-pressed="fileMode === 'code'" @click="showCode">{{ t("files.code") }}</button>
          <button type="button" :aria-pressed="fileMode === 'diff'" @click="showDiff"><span class="file-diff-dot" :data-status="gitStatus" aria-hidden="true" />{{ t("files.diff") }}</button>
        </div>
        <div v-if="fileMode === 'diff' && !editing" class="ui-segmented file-diff-scope" role="group" :aria-label="t('files.diffScope')">
          <button type="button" :aria-pressed="!diffStaged" @click="diffStaged = false">{{ t("git.unstaged") }}</button>
          <button type="button" :aria-pressed="diffStaged" @click="diffStaged = true">{{ t("git.staged") }}</button>
        </div>
        <button v-if="fileMode === 'diff' && !editing && diffLines && diffLines.length > 0" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('diff.askFileReview')" v-tooltip="t('diff.askFileReview')" @click="askAiReviewFileDiff">
          <Sparkles aria-hidden="true" />
        </button>
        <template v-if="editing">
          <div v-if="dirty" class="ui-segmented file-draft-switch" role="group" :aria-label="t('files.draftDiff')">
            <button type="button" :aria-pressed="draftView === 'edit'" @click="draftView = 'edit'">{{ t("files.edit") }}</button>
            <button type="button" :aria-pressed="draftView === 'diff'" @click="draftView = 'diff'">{{ t("files.previewDiff") }}</button>
          </div>
          <button v-if="text !== undefined" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.wrap')" :aria-pressed="files.wrap" v-tooltip="t('files.wrap')" @click="files.wrap = !files.wrap">
            <WrapText aria-hidden="true" />
          </button>
          <button v-if="activeText !== undefined && draftView === 'edit'" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.findInFile')" v-tooltip="withKeys(t('files.findInFile'), 'findInSession')" @click="openFind">
            <Search aria-hidden="true" />
          </button>
          <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="!dirty || file.saving" v-tooltip="t('files.saveShortcut', { key: saveKey })" @click="save()">
            <Check aria-hidden="true" />{{ t(file.saving ? "files.saving" : "files.save") }}
          </button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.stopEditing')" v-tooltip="t('files.stopEditing')" @click="stopEditing">
            <X aria-hidden="true" />
          </button>
        </template>
        <template v-else>
          <button v-if="previewable && fileMode === 'code'" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="mode === 'preview' ? t('files.source') : t('files.preview')" v-tooltip="mode === 'preview' ? t('files.source') : t('files.preview')" @click="mode = mode === 'preview' ? 'source' : 'preview'">
            <Code v-if="mode === 'preview'" aria-hidden="true" />
            <Eye v-else aria-hidden="true" />
          </button>
          <button v-if="text !== undefined && mode === 'source' && fileMode === 'code'" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.wrap')" :aria-pressed="files.wrap" v-tooltip="t('files.wrap')" @click="files.wrap = !files.wrap">
            <WrapText aria-hidden="true" />
          </button>
          <button v-if="text !== undefined && !editing && fileMode === 'code'" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.findInFile')" v-tooltip="withKeys(t('files.findInFile'), 'findInSession')" @click="openFind">
            <Search aria-hidden="true" />
          </button>
          <button v-if="editable && fileMode === 'code'" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.edit')" v-tooltip="t('files.edit')" @click="startEditing">
            <Pencil aria-hidden="true" />
          </button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.reload')" v-tooltip="t('files.reload')" @click="files.reload(sessionId, file.path)">
            <RefreshCw aria-hidden="true" />
          </button>
          <template v-if="canChooseWorkspace">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.openExternal')" v-tooltip="t('files.openExternal')" @click="openExternally(false)">
              <ExternalLink aria-hidden="true" />
            </button>
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.reveal')" v-tooltip="t('files.reveal')" @click="openExternally(true)">
              <FolderOpen aria-hidden="true" />
            </button>
          </template>
        </template>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.copyPath')" v-tooltip="t('files.copyPathHint')" @click="copyPath">
          <Copy aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.addToMessage')" v-tooltip="t('files.addToMessage')" @click="mentionFile">
          <AtSign aria-hidden="true" />
        </button>
      </div>
    </div>
    <div v-if="findOpen" class="file-find" role="search" :aria-label="t('files.findInFile')" :data-empty="(lineJumpTarget !== undefined ? lineJumpTarget > searchLines.length : findQuery !== '' && findMatches.length === 0 && !findInvalid) ? '' : undefined">
      <div class="file-find-row">
        <button v-if="editing" type="button" class="ui-icon-button file-replace-toggle" data-variant="ghost" data-size="xs" :aria-expanded="replaceOpen" :aria-label="t('files.toggleReplace')" v-tooltip="{ text: t('files.toggleReplace'), keys: mac ? '⌘H' : 'Ctrl+H' }" @mousedown.prevent @click="replaceOpen = !replaceOpen">
          <ChevronDown v-if="replaceOpen" aria-hidden="true" />
          <ChevronRight v-else aria-hidden="true" />
        </button>
        <Search :size="14" class="file-find-icon" aria-hidden="true" />
        <input ref="findInput" v-model="findQuery" class="file-find-input" type="text" :placeholder="t('files.findInFile')" :aria-label="t('files.findInFile')" :aria-invalid="findInvalid ? 'true' : undefined" autocomplete="off" autocapitalize="off" spellcheck="false" @keydown="onFindKeydown">
        <span class="file-find-count" aria-live="polite">{{ findCount }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="findMatchCase" :aria-label="t('find.matchCase')" v-tooltip="t('find.matchCase')" @mousedown.prevent @click="toggleMatchCase">
          <CaseSensitive aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="findRegex" :aria-label="t('files.findRegex')" v-tooltip="t('files.findRegex')" @mousedown.prevent @click="toggleFindRegex">
          <Regex aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="findMatches.length === 0" :aria-label="t('find.previous')" v-tooltip="t('find.previous')" @mousedown.prevent @click="stepFind(-1)">
          <ChevronUp aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="findMatches.length === 0" :aria-label="t('find.next')" v-tooltip="t('find.next')" @mousedown.prevent @click="stepFind(1)">
          <ChevronDown aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('find.close')" v-tooltip="{ text: t('find.close'), keys: 'Esc' }" @mousedown.prevent @click="closeFind">
          <X aria-hidden="true" />
        </button>
      </div>
      <div v-if="editing && replaceOpen" class="file-replace-row">
        <Replace :size="14" class="file-find-icon" aria-hidden="true" />
        <input ref="replaceInput" v-model="replaceQuery" class="file-find-input" type="text" :placeholder="t('files.replacePlaceholder')" :aria-label="t('files.replacePlaceholder')" autocomplete="off" autocapitalize="off" spellcheck="false" @keydown="onReplaceKeydown">
        <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="findMatches.length === 0 || findInvalid" :title="t('files.replaceOne')" @mousedown.prevent @click="replaceCurrent">
          {{ t("files.replaceOne") }}
        </button>
        <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="findMatches.length === 0 || findInvalid" :title="t('files.replaceAll')" @mousedown.prevent @click="replaceAll">
          <ReplaceAll :size="13" aria-hidden="true" />{{ t("files.replaceAll") }}
        </button>
      </div>
      <p v-if="findError" class="file-find-error" role="alert">{{ findError }}</p>
    </div>
    <p v-if="file.error" class="ui-banner file-banner" data-tone="danger" role="alert">{{ file.error }}</p>
    <div v-if="file.stale && dirty" class="ui-banner file-banner file-conflict" data-tone="warning" role="alert">
      <span>{{ t("files.changedOnDisk") }}</span>
      <span class="file-conflict-actions">
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="discardChanges">{{ t("files.discard") }}</button>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="file.saving" @click="save(true)">{{ t("files.overwrite") }}</button>
      </span>
    </div>
    <p v-if="view?.kind === 'text' && view.truncated" class="ui-banner file-banner" data-tone="warning">{{ t("files.truncated") }}</p>
    <p v-if="view?.kind === 'text' && view.lossy" class="ui-banner file-banner" data-tone="warning">{{ t("files.lossy") }}</p>
    <p v-if="converted" class="ui-banner file-banner" data-tone="info">{{ t(converted === "xlsx" ? "files.convertedXlsx" : converted === "pptx" ? "files.convertedPptx" : "files.convertedDocx") }}</p>
    <div ref="scroller" class="file-body" @scroll.passive="onBodyScroll" @mousedown="onBodyMousedown" @mouseup="!editing && readSelection()" @click="onBodyClick">
      <div v-if="view?.kind === 'image'" class="file-image" @contextmenu="imageMenu?.open($event, fileName)"><img :src="`data:${view.mime};base64,${view.data}`" :alt="label" /></div>
      <p v-else-if="view?.kind === 'binary'" class="file-empty">{{ t("files.binary") }}</p>
      <FileEditor v-else-if="editing && draftView === 'edit'" ref="editor" :text="editorText" :lang="languageLabel" :wrap="files.wrap" :label="label" :find-matches="findOpen ? findMatches : undefined" :current-find-line="currentFindLine" @update:text="files.setDraft(sessionId, file.path, $event)" @save="save()" @select="readSelection" @cancel="!dirty && files.finish(sessionId, file.path)" @caret="onCaret" />
      <div v-else-if="editing" class="file-draft-diff">
        <div class="file-draft-diff-head">
          <span class="file-draft-diff-title">{{ t("files.draftDiff") }}</span>
          <span class="ui-badge file-draft-diff-count" data-size="sm" data-tone="primary" data-mono>+{{ draftStats.added }} / -{{ draftStats.removed }}</span>
          <button type="button" class="ui-button file-draft-revert" data-variant="secondary" data-size="xs" :disabled="file.saving" @click="discardChanges"><Undo2 aria-hidden="true" />{{ t("files.revertDraft") }}</button>
        </div>
        <DiffLines v-if="draftDiff && draftDiff.length > 0" :lines="draftDiff" numbered view-switch :lang="languageLabel" />
        <p v-else class="file-empty">{{ t("git.noDiff") }}</p>
      </div>
      <div v-else-if="fileMode === 'diff'" class="file-diff" tabindex="0" @keydown="onDiffKeydown">
        <p v-if="diffError" class="ui-banner file-banner" data-tone="danger" role="alert">{{ diffError }}</p>
        <div v-else-if="diffLoading && diffLines === undefined" class="ui-skeleton-stack" role="status" :aria-label="t('common.loading')">
          <span class="ui-skeleton ui-skeleton-line" style="width: 65%" />
          <span class="ui-skeleton ui-skeleton-line" style="width: 90%" />
          <span class="ui-skeleton ui-skeleton-line" style="width: 78%" />
        </div>
        <p v-else-if="diffBinary" class="file-empty">{{ t("git.binaryFile") }}</p>
        <p v-else-if="diffLines === undefined || diffLines.length === 0" class="file-empty">{{ t("git.noDiff") }}</p>
        <template v-else>
          <DiffLines
            ref="diffViewer"
            :lines="diffLines"
            numbered
            jumpable
            view-switch
            askable
            :lang="languageLabel"
            :hunk-actions="fileHunkActions"
            :hunk-busy="hunkBusy || connection.phase !== 'connected'"
            @jump="jumpToCodeLine"
            @stage-hunk="applyFileHunk('stage', $event)"
            @unstage-hunk="applyFileHunk('unstage', $event)"
            @discard-hunk="applyFileHunk('discard', $event)"
            @ask-hunk="askAiHunk($event)"
          />
          <p v-if="diffTruncated" class="ui-banner file-banner" data-tone="warning">{{ t("git.diffTruncated") }}</p>
        </template>
      </div>
      <div v-else-if="mode === 'preview' && markdown && text !== undefined" class="file-preview"><ChatMarkdown :content="text" :final="true" :message-id="`file:${file.path}`" /></div>
      <div v-else-if="mode === 'preview' && text !== undefined" class="file-image is-svg" @contextmenu="imageMenu?.open($event, fileName)"><img :src="svgSource" :alt="label" /></div>
      <div v-else-if="text !== undefined" ref="code" class="file-code" :data-wrap="files.wrap" :data-long="lines.length > 2000 || undefined" :style="{ '--gutter': `${String(lines.length).length}ch` }" v-html="html" />
      <div v-if="selected && files.supports(sessionId, 'session.files.read')" class="file-add-selection" :style="selectionStyle" @mousedown.prevent>
        <button type="button" class="ui-button" data-variant="primary" data-size="sm" :aria-label="t('files.referenceLines')" v-tooltip="{ text: t('files.referenceLines'), keys: mac ? '⌥L' : 'Alt+L' }" @click="referenceLines">
          <AtSign aria-hidden="true" />{{ t("files.referenceLines") }}
        </button>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :aria-label="t('files.pasteCode')" v-tooltip="t('files.pasteCode')" @click="addToMessage">
          <MessageSquarePlus aria-hidden="true" />{{ t("files.pasteCode") }}
        </button>
        <button type="button" class="ui-button file-selection-ai" data-variant="secondary" data-size="sm" :aria-label="t('files.askSelection')" v-tooltip="t('files.askSelection')" @click="askAiSelection">
          <Sparkles aria-hidden="true" />{{ t("files.askSelection") }}
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.copyLineRef')" v-tooltip="t('files.copyLineRef')" @click="copyLineReference">
          <Copy aria-hidden="true" />
        </button>
      </div>
    </div>
    <footer v-if="editing || (text !== undefined && fileMode === 'code' && mode === 'source')" class="file-status" :aria-label="t('files.statusBar')">
      <input v-if="lineJumpOpen" ref="lineJumpInput" v-model="lineQuery" class="file-status-input" type="text" inputmode="numeric" :aria-label="t('files.lineNumber')" :placeholder="t('files.lineNumber')" @keydown="onLineJumpKeydown" @blur="closeLineJump">
      <button v-else-if="editing" type="button" class="file-status-position" :aria-label="t('files.goToLine')" v-tooltip="t('files.goToLine')" @click="openLineJump">
        {{ t("files.caretPosition", { line: caret.line, column: caret.column }) }}
      </button>
      <button v-else type="button" class="file-status-position" :aria-label="t('files.goToLine')" v-tooltip="t('files.goToLineHint')" @mousedown.prevent @click="openLineJump">
        {{ t("files.totalLines", { count: lines.length }, lines.length) }}
      </button>
      <span v-if="editing && caret.selectedChars > 0" class="file-status-selection">
        {{ t("files.selectedChars", { count: caret.selectedChars }, caret.selectedChars) }} · {{ t("files.selectedLines", { count: caret.selectedLines }, caret.selectedLines) }}
      </span>
      <span v-else-if="!editing && selected" class="file-status-selection">
        {{ selected.endLine > selected.line ? `L${selected.line}–L${selected.endLine}` : `L${selected.line}` }}
      </span>
      <span v-if="editing && caret.indent" class="file-status-meta">{{ caret.indent }}</span>
      <span v-if="languageLabel" class="file-status-meta">{{ languageLabel }}</span>
      <span v-if="!editing && fileSizeLabel" class="file-status-meta">{{ fileSizeLabel }}</span>
      <button v-if="editing" type="button" class="ui-button file-status-quote" data-variant="ghost" data-size="xs" :aria-label="t('files.quoteLine')" v-tooltip="t('files.quoteLine')" @click="quoteLineToChat">
        <MessageSquarePlus aria-hidden="true" />{{ t("files.quoteLine") }}
      </button>
      <button v-else-if="selected && files.supports(sessionId, 'session.files.read')" type="button" class="ui-button file-status-quote" data-variant="ghost" data-size="xs" :aria-label="t('files.referenceLines')" v-tooltip="{ text: t('files.referenceLines'), keys: mac ? '⌥L' : 'Alt+L' }" @mousedown.prevent @click="referenceLines">
        <AtSign aria-hidden="true" />{{ t("files.referenceLines") }}
      </button>
      <span v-if="editing && dirty" class="file-status-dirty"><span class="file-status-dot" aria-hidden="true" />{{ t("files.unsaved") }}</span>
      <span v-if="editing && dirty" class="ui-badge file-status-diff" data-size="sm" data-tone="primary" data-mono>+{{ draftStats.added }} / -{{ draftStats.removed }}</span>
      <button v-if="editing && dirty" type="button" class="ui-button file-status-discard" data-variant="ghost" data-size="xs" :disabled="file.saving" @click="discardChanges">{{ t("files.discard") }}</button>
    </footer>
  </div>
</template>

<style scoped>
.file-viewer { display: flex; min-width: 0; min-height: 0; flex-direction: column; }
.file-toolbar { position: relative; display: flex; min-width: 0; height: 36px; flex: none; align-items: center; gap: var(--space-2); padding: 0 var(--space-2) 0 var(--space-3); border-bottom: 1px solid var(--border); }
.file-breadcrumb { position: relative; display: flex; min-width: 0; flex: 1 1 auto; align-items: center; justify-content: flex-start; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); }
.file-breadcrumb[data-truncated] { justify-content: flex-end; padding-left: 16px; }
.file-crumb-track { display: flex; flex: none; align-items: center; gap: 2px; }
.file-crumb-more { position: absolute; top: 0; bottom: 0; left: 0; z-index: 1; display: inline-flex; align-items: center; padding: 0 4px; background: var(--background); color: var(--muted-foreground); }
.file-crumb-sep { flex: none; color: var(--muted-foreground); opacity: .65; }
.file-crumb-dir, .file-crumb-file { display: inline-flex; height: var(--control-xs); align-items: center; padding: 0 4px; border: 0; border-radius: var(--control-xs-radius); background: transparent; color: var(--muted-foreground); font: inherit; line-height: 1.2; white-space: nowrap; }
.file-crumb-dir { cursor: pointer; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.file-crumb-dir:hover { background: var(--hover); color: var(--foreground); }
.file-crumb-dir:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.file-outline { display: flex; align-items: center; }
.file-outline-trigger { gap: var(--space-1); padding-inline: var(--space-2); }
.file-outline-trigger > svg { width: 13px; height: 13px; }
.file-outline-menu { position: absolute; top: calc(100% + var(--space-1)); right: var(--space-2); z-index: var(--z-popover); display: flex; width: min(280px, calc(100% - var(--space-4))); flex-direction: column; padding: var(--space-1); }
.file-outline-list { display: flex; max-height: 260px; flex-direction: column; gap: 2px; overflow-y: auto; }
.file-outline-item { gap: var(--space-2); padding-left: calc(var(--space-2) + var(--outline-depth, 0) * 12px); font-size: var(--text-sm); }
.file-outline-kind { flex: none; min-width: 4.6em; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); text-transform: uppercase; }
.file-outline-name { min-width: 0; flex: 1; overflow: hidden; font-family: var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.file-outline-line { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.file-outline-empty { margin: 0; padding: var(--space-2) var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); }
.file-banner { flex: none; margin: var(--space-2) var(--space-3) 0; }
.file-conflict { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.file-conflict-actions { display: inline-flex; gap: var(--space-2); }
.file-body { position: relative; min-height: 0; flex: 1; overflow: auto; }
.file-image { display: grid; min-height: 100%; place-items: center; padding: var(--space-4); }
.file-image > img { max-width: 100%; height: auto; }
.file-empty { display: grid; min-height: 100%; place-items: center; margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.file-preview { padding: var(--space-3) var(--space-4); }
.file-add-selection { position: absolute; z-index: 2; display: inline-flex; align-items: center; gap: var(--space-1); padding: var(--space-1); border: 1px solid var(--border); border-radius: var(--control-md-radius); background: var(--card); box-shadow: var(--shadow-sm); animation: ui-rise-in var(--duration-fast) var(--ease-spring) both; }
.file-mode-switch { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.file-mode-switch > button { height: 22px; gap: 5px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.file-mode-switch > button[aria-pressed="true"] { color: var(--primary-ink); }
.file-diff-dot { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--primary); }
.file-diff-dot[data-status="M"], .file-diff-dot[data-status="?"], .file-diff-dot[data-status="U"] { background: var(--warning); }
.file-diff-dot[data-status="A"] { background: var(--success); }
.file-diff-dot[data-status="D"] { background: var(--danger); }
.file-diff { min-width: 0; }
.file-draft-switch { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.file-draft-switch > button { height: 22px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.file-draft-switch > button[aria-pressed="true"] { color: var(--primary-ink); }
.file-draft-diff { min-width: 0; }
.file-draft-diff-head { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-3); border-bottom: 1px solid var(--border); background: var(--muted); }
.file-draft-diff-title { color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.file-draft-diff-count { flex: none; }
.file-draft-revert { margin-left: auto; flex: none; }
.file-find { flex: none; border-bottom: 1px solid var(--border); font-size: var(--text-sm); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.file-find:focus-within { border-color: color-mix(in oklab, var(--ring) 60%, var(--border)); }
.file-find-row { display: flex; min-width: 0; align-items: center; gap: 2px; padding: 3px var(--space-2) 3px var(--space-3); }
.file-replace-row { display: flex; min-width: 0; align-items: center; gap: 4px; padding: 3px var(--space-2) 4px calc(var(--space-3) + 24px); border-top: 1px solid color-mix(in oklab, var(--border) 70%, transparent); }
.file-replace-toggle { flex: none; margin-left: -6px; color: var(--muted-foreground); }
.file-find-icon { flex: none; margin-right: var(--space-1); color: var(--muted-foreground); }
.file-find-input { min-width: 0; flex: 1; height: var(--control-sm); padding: 0; border: 0; background: transparent; color: var(--foreground); font: inherit; outline: none; }
.file-find-input::placeholder { color: var(--muted-foreground); }
.file-find-count { flex: none; margin-inline: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.file-find[data-empty] .file-find-count { color: var(--danger); }
.file-find .ui-icon-button[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.file-find-error { margin: 0; padding: var(--space-1) var(--space-3) var(--space-2); border-top: 1px solid var(--border); color: var(--danger); font-size: var(--text-xs); }
.file-body :deep(.file-line.is-find-match) { --line-bg: color-mix(in oklab, var(--highlight) 30%, var(--background)); }
.file-body :deep(.file-line.is-find-current) { --line-bg: color-mix(in oklab, var(--warning) 13%, var(--background)); box-shadow: inset 2px 0 0 var(--warning); }
.file-body :deep(.file-line.is-find-current)::before { box-shadow: inset 2px 0 0 var(--warning); }
.file-body :deep(.file-line.is-outline-target) { --line-bg: color-mix(in oklab, var(--primary) 14%, var(--background)); box-shadow: inset 2px 0 0 var(--primary); }
.file-body :deep(.file-line.is-outline-target)::before { box-shadow: inset 2px 0 0 var(--primary); }
:global(.dark .file-body .file-line.is-find-match) { --line-bg: color-mix(in oklab, var(--highlight) 85%, var(--background)); }
:global(.dark .file-body .file-line.is-find-current) { --line-bg: color-mix(in oklab, var(--warning) 20%, var(--background)); box-shadow: inset 2px 0 0 var(--warning); }
:global(.dark .file-body .file-line.is-find-current::before) { box-shadow: inset 2px 0 0 var(--warning); }
:global(.dark .file-body .file-line.is-outline-target) { --line-bg: color-mix(in oklab, var(--primary) 24%, var(--background)); box-shadow: inset 2px 0 0 var(--primary); }
:global(.dark .file-body .file-line.is-outline-target::before) { box-shadow: inset 2px 0 0 var(--primary); }
.file-status { display: flex; min-width: 0; height: 26px; flex: none; align-items: center; gap: var(--space-2); overflow: hidden; padding: 0 var(--space-3); border-top: 1px solid var(--border); background: var(--background); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.file-status-position { display: inline-flex; flex: none; height: 20px; align-items: center; justify-content: center; padding: 0 var(--space-1); border: 0; border-radius: var(--control-xs-radius); background: transparent; color: var(--foreground); font: inherit; font-variant-numeric: tabular-nums; line-height: 1.2; cursor: pointer; transition: background-color var(--duration-hover) ease; }
.file-status-position:hover { background: var(--hover); }
.file-status-position:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.file-status-input { width: 7ch; height: 20px; flex: none; padding: 0 4px; border: 1px solid var(--border); border-radius: var(--control-xs-radius); background: var(--muted); color: var(--foreground); font: inherit; font-variant-numeric: tabular-nums; outline: none; }
.file-status-input:focus-visible { border-color: var(--primary); box-shadow: var(--focus-ring); }
.file-status-selection, .file-status-meta { flex: none; overflow: hidden; text-overflow: ellipsis; }
.file-status-quote { flex: none; }
.file-status-dirty { display: inline-flex; min-width: 0; align-items: center; gap: 5px; margin-left: auto; overflow: hidden; color: var(--warning); text-overflow: ellipsis; }
.file-status-dot { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--warning); }
.file-status-discard { flex: none; color: var(--danger); }
.file-image.is-svg {
  --checker-a: color-mix(in oklab, var(--foreground) 4%, var(--background));
  --checker-b: color-mix(in oklab, var(--foreground) 10%, var(--background));
  background-color: var(--checker-a);
  background-image: conic-gradient(from 90deg at 50% 50%, var(--checker-b) 25%, var(--checker-a) 0 50%, var(--checker-b) 0 75%, var(--checker-a) 0);
  background-size: 16px 16px;
}
:global(.dark .file-image.is-svg) {
  --checker-a: color-mix(in oklab, var(--foreground) 6%, var(--background));
  --checker-b: color-mix(in oklab, var(--foreground) 13%, var(--background));
}
.file-image.is-svg > img { background: transparent; }
@media (prefers-reduced-motion: reduce) {
  .file-add-selection, .file-find { animation: none; }
  .file-crumb-dir, .file-status-position { transition: none; }
}
</style>
